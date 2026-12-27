//! Progressive libopusfile input for a cold Data Saver start. Only the
//! decoder worker may block. Rodio receives up to three seconds of PCM.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};

#[repr(C)]
struct Callbacks {
    read: unsafe extern "C" fn(*mut c_void, *mut u8, i32) -> i32,
    seek: Option<unsafe extern "C" fn(*mut c_void, i64, i32) -> i32>,
    tell: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
    close: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

unsafe extern "C" {
    fn op_open_callbacks(
        input: *mut c_void,
        callbacks: *const Callbacks,
        initial: *const u8,
        len: usize,
        error: *mut i32,
    ) -> *mut c_void;
}

// The cache and decoder share one allocation, even when playback is paused
// and the server finishes the entire download ahead of the decoder.
enum Buffer {
    Growing(Vec<u8>),
    Complete(Bytes),
}

type Shared = Arc<(Mutex<Buffer>, Condvar)>;

pub struct Feed(Shared);

impl Feed {
    pub fn push(&self, chunk: &[u8]) {
        let (buffer, signal) = &*self.0;
        if let Buffer::Growing(data) = &mut *buffer.lock().unwrap() {
            data.extend_from_slice(chunk);
        }
        signal.notify_all();
    }

    pub fn finish(self) -> Bytes {
        let mut buffer = self.0.0.lock().unwrap();
        let Buffer::Growing(data) = &mut *buffer else {
            unreachable!()
        };
        let bytes = Bytes::from(std::mem::take(data));
        *buffer = Buffer::Complete(bytes.clone());
        bytes
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // Cancellation or a failed request must also release a waiting reader.
        let (buffer, signal) = &*self.0;
        if let Ok(mut data) = buffer.lock()
            && matches!(*data, Buffer::Growing(_))
        {
            *data = Buffer::Complete(Bytes::new());
        }
        signal.notify_all();
    }
}

struct Input {
    shared: Shared,
    offset: usize,
    active: std::sync::Weak<AtomicU64>,
}

unsafe extern "C" fn read(input: *mut c_void, dst: *mut u8, len: i32) -> i32 {
    if len <= 0 {
        return 0;
    }
    // SAFETY: op_open_callbacks calls this synchronously, with the worker's
    // exclusive Input pointer and a writable buffer of len bytes.
    let input = unsafe { &mut *input.cast::<Input>() };
    let (buffer, signal) = &*input.shared;
    let Ok(guard) = buffer.lock() else { return -1 };
    let Ok(guard) = signal.wait_while(guard, |b| {
        input.active.strong_count() > 0
            && matches!(b, Buffer::Growing(v) if v.len() <= input.offset)
    }) else {
        return -1;
    };
    if input.active.strong_count() == 0 {
        return -1;
    }
    let bytes: &[u8] = match &*guard {
        Buffer::Growing(data) => data,
        Buffer::Complete(data) => data,
    };
    let Some(remaining) = bytes.get(input.offset..) else {
        return -1;
    };
    let count = remaining.len().min(len as usize);
    unsafe { std::ptr::copy_nonoverlapping(remaining.as_ptr(), dst, count) };
    input.offset += count;
    count as i32
}

const CALLBACKS: Callbacks = Callbacks {
    read,
    seek: None,
    tell: None,
    close: None,
};
const BLOCK: usize = 4800 * 2; // 100 ms, stereo

// The growing response cannot seek with libopusfile. A new reader can replay
// its buffered prefix on a worker without starting another HTTP request.
#[derive(Clone)]
pub struct StreamHandle {
    shared: Shared,
    runtime: tokio::runtime::Handle,
    position_ms: Arc<AtomicU64>,
}

impl StreamHandle {
    pub fn position_ms(&self) -> u64 {
        self.position_ms.load(Ordering::Relaxed)
    }

    pub fn restart(&self, target_ms: u64) -> Stream {
        let (stream, worker) = Stream::new(self.shared.clone(), target_ms, self.runtime.clone());
        // Release abandoned readers even if the network has stalled.
        self.shared.1.notify_all();
        self.runtime
            .spawn_blocking(move || worker.run(target_ms, None));
        stream
    }
}

pub struct Stream {
    pub handle: StreamHandle,
    blocks: Receiver<Vec<f32>>,
    current: std::vec::IntoIter<f32>,
    padding: usize,
    played_samples: u64,
}

impl Stream {
    pub fn start(ready: tokio::sync::oneshot::Sender<Self>, initial: Vec<u8>) -> Feed {
        let shared = Arc::new((Mutex::new(Buffer::Growing(initial)), Condvar::new()));
        let runtime = tokio::runtime::Handle::current();
        let (stream, worker) = Self::new(shared.clone(), 0, runtime.clone());
        runtime.spawn_blocking(move || worker.run(0, Some((ready, stream))));
        Feed(shared)
    }

    fn new(shared: Shared, target_ms: u64, runtime: tokio::runtime::Handle) -> (Self, Worker) {
        let (out, blocks) = mpsc::sync_channel(30);
        let position_ms = Arc::new(AtomicU64::new(target_ms));
        let active = Arc::downgrade(&position_ms);
        let stream = Self {
            handle: StreamHandle {
                shared: shared.clone(),
                runtime,
                position_ms,
            },
            blocks,
            current: Vec::new().into_iter(),
            padding: 0,
            played_samples: target_ms.saturating_mul(96),
        };
        let input = Input {
            shared,
            offset: 0,
            active,
        };
        (stream, Worker { input, out })
    }
}

struct Worker {
    input: Input,
    out: mpsc::SyncSender<Vec<f32>>,
}

impl Worker {
    fn run(
        self,
        target_ms: u64,
        mut startup: Option<(tokio::sync::oneshot::Sender<Stream>, Stream)>,
    ) {
        let Self { mut input, out } = self;
        // SAFETY: input remains in place until the decoder is dropped.
        // No close callback is provided, so Rust retains ownership.
        let file = unsafe {
            op_open_callbacks(
                std::ptr::from_mut(&mut input).cast(),
                &CALLBACKS,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            )
        };
        let Some(file) = NonNull::new(file) else {
            return;
        };
        let mut decoder = Opus::from_handle(file, Bytes::new(), -1);
        // 48 kHz stereo. Reads wait only for the requested audio, and
        // dropping the previous player cancels its reader on the next read.
        let mut skip = target_ms.saturating_mul(96) as usize;
        while skip > 0 {
            // Decode a packet, then skip its buffered samples in one step.
            if decoder.next().is_none() {
                return;
            }
            let buffered = (decoder.end - decoder.at).min(skip - 1);
            decoder.at += buffered;
            skip -= buffered + 1;
        }
        for index in 1.. {
            let samples: Vec<_> = decoder.by_ref().take(BLOCK).collect();
            if samples.is_empty() || out.send(samples).is_err() {
                break;
            }
            if index == 10
                && let Some((tx, stream)) = startup.take()
                && tx.send(stream).is_err()
            {
                break;
            }
        }
    }
}

impl Iterator for Stream {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.padding > 0 {
            self.padding -= 1;
            return Some(0.);
        }
        if self.current.len() == 0 {
            match self.blocks.try_recv() {
                Ok(block) => self.current = block.into_iter(),
                Err(TryRecvError::Disconnected) => return None,
                // Never stall the device on a network underrun. Pad whole frames.
                Err(TryRecvError::Empty) => {
                    self.padding = 959;
                    return Some(0.);
                }
            }
        }
        // Count actual PCM only. Padding while waiting for a distant seek
        // must not advance the playhead. Publish the clock every 10 ms.
        self.played_samples += 1;
        if self.played_samples.is_multiple_of(960) {
            self.handle
                .position_ms
                .store(self.played_samples / 96, Ordering::Relaxed);
        }
        self.current.next()
    }
}

impl Source for Stream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        ChannelCount::new(2).unwrap()
    }
    fn sample_rate(&self) -> SampleRate {
        SampleRate::new(48000).unwrap()
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_unblocks_the_worker() {
        let (ready, rx) = tokio::sync::oneshot::channel();
        drop(Stream::start(ready, b"OggS".to_vec()));
        assert!(
            tokio::time::timeout(Duration::from_secs(2), rx)
                .await
                .unwrap()
                .is_err()
        );
    }

    fn opus_fixture() -> Vec<u8> {
        // Extend the synthetic fixture to eleven audio pages. Each original
        // page has thirteen 20ms packets with a trim on the final page.
        let clip = include_bytes!("../../dev/fixtures/test-tone.opus");
        let offset = clip.windows(4).rposition(|w| w == b"OggS").unwrap();
        let mut data = clip[..offset].to_vec();
        for i in 0..11u32 {
            let mut page = clip[offset..].to_vec();
            let granule = 12480 * i as u64 + if i == 10 { 12312 } else { 12480 };
            if i != 10 {
                page[5] = 0;
            }
            page[6..14].copy_from_slice(&granule.to_le_bytes());
            page[18..22].copy_from_slice(&(i + 2).to_le_bytes());
            page[22..26].fill(0);
            let mut crc = 0u32;
            for &b in &page {
                crc ^= (b as u32) << 24;
                for _ in 0..8 {
                    crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
                }
            }
            page[22..26].copy_from_slice(&crc.to_le_bytes());
            data.extend(page);
        }
        data
    }

    #[tokio::test]
    async fn starts_before_eof_and_preserves_opus_trim() {
        let data = opus_fixture();
        let (ready, rx) = tokio::sync::oneshot::channel();
        let feed = Stream::start(ready, Vec::new());
        for chunk in data.chunks(317) {
            feed.push(chunk);
        }
        let stream = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(feed.finish(), data);
        let samples: Vec<_> = stream.blocks.into_iter().flatten().collect();
        let expected: Vec<_> = open(data.into()).unwrap().collect();
        assert_eq!(samples.len(), expected.len());
        assert!(samples == expected);
    }

    #[tokio::test]
    async fn seeking_uses_buffered_audio_and_waits_only_for_missing_samples() {
        let data = opus_fixture();
        let expected: Vec<_> = open(data.clone().into()).unwrap().collect();
        let (ready, rx) = tokio::sync::oneshot::channel();
        let feed = Stream::start(ready, data[..32768].to_vec());
        let mut stream = tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .unwrap()
            .unwrap();

        // Neither direction needs the last part of the response.
        for target in [800, 125] {
            stream = stream.handle.restart(target);
            let block = stream.blocks.recv_timeout(Duration::from_secs(2)).unwrap();
            let start = target as usize * 96;
            assert!(block == expected[start..start + BLOCK]);
        }

        // Skip beyond the buffer, then change our mind while it is stalled.
        stream = stream.handle.restart(2600);
        assert!(stream.by_ref().take(BLOCK).all(|x| x == 0.));
        assert_eq!(stream.handle.position_ms(), 2600);
        stream = stream.handle.restart(2400);
        feed.push(&data[32768..]);
        let block = stream.blocks.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(block == expected[2400 * 96..2400 * 96 + BLOCK]);
        assert_eq!(feed.finish(), data);
    }

    #[tokio::test]
    async fn data_saver_starts_before_the_last_http_chunk() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut client = crate::subsonic::SubsonicClient::new(&url, "test", "test").unwrap();
        client.transcode = true;
        let (release, wait) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&socket).read_line(&mut request).unwrap();
            assert!(request.contains("format=opus") && request.contains("maxBitRate=128"));
            let data = opus_fixture();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                data.len()
            )
            .unwrap();
            socket.write_all(&data[..32768]).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            socket.write_all(&data[32768..]).unwrap();
            data
        });
        let (ready, rx) = tokio::sync::oneshot::channel();
        let work = tokio::spawn(async move { client.fetch_audio("tone", Some(ready)).await });
        let mut stream = tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .unwrap()
            .unwrap();
        assert!(stream.by_ref().take(9600).any(|x| x.abs() > 0.01));
        release.send(()).unwrap();
        assert_eq!(work.await.unwrap().unwrap(), server.join().unwrap());
    }
}
