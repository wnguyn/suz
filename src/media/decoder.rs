//! Rodio's built-in codecs plus seekable Ogg Opus for Subsonic streams.
#[path = "decoder_stream.rs"]
mod stream;
use bytes::Bytes;
use rodio::{ChannelCount, SampleRate, Source, source::SeekError};
use std::{ffi::c_void, io::Cursor, ptr::NonNull, time::Duration};
pub use stream::{Feed, Stream, StreamHandle};

pub fn is_opus(data: &[u8]) -> bool {
    data.starts_with(b"OggS")
        && data.get(26).is_some_and(|&n| {
            data[27..]
                .get(n as usize..)
                .is_some_and(|packet| packet.starts_with(b"OpusHead"))
        })
}

pub fn open(data: Bytes) -> anyhow::Result<Box<dyn Source + Send>> {
    if is_opus(&data) {
        Ok(Box::new(Opus::new(data)?))
    } else {
        Ok(Box::new(rodio::Decoder::builder()
            .with_byte_len(data.len() as u64)
            .with_data(Cursor::new(data))
            .with_gapless(true)
            .build()?))
    }
}

#[link(name = "opusfile")]
unsafe extern "C" {
    fn op_open_memory(data: *const u8, len: usize, error: *mut i32) -> *mut c_void;
    fn op_free(file: *mut c_void);
    fn op_pcm_total(file: *const c_void, link: i32) -> i64;
    fn op_pcm_seek(file: *mut c_void, frame: i64) -> i32;
    fn op_read_float_stereo(file: *mut c_void, dst: *mut f32, samples: i32) -> i32;
}

struct Opus {
    file: NonNull<c_void>,
    _data: Bytes,
    frames: i64,
    buffer: Box<[f32; 11520]>,
    at: usize,
    end: usize,
}

// SAFETY: The handle is exclusively owned, never shared, and libopusfile has
// no thread affinity. The immutable backing allocation moves with the handle.
unsafe impl Send for Opus {}

impl Opus {
    fn new(data: Bytes) -> anyhow::Result<Self> {
        let mut error = 0;
        // SAFETY: Bytes has a stable allocation retained until after op_free.
        let file = NonNull::new(unsafe { op_open_memory(data.as_ptr(), data.len(), &mut error) })
            .ok_or_else(|| anyhow::anyhow!("invalid Ogg Opus stream ({error})"))?;
        // SAFETY: The open handle is valid; -1 selects all links.
        let frames = unsafe { op_pcm_total(file.as_ptr(), -1) };
        Ok(Self::from_handle(file, data, frames))
    }

    fn from_handle(file: NonNull<c_void>, data: Bytes, frames: i64) -> Self {
        Self {
            file,
            _data: data,
            frames,
            buffer: Box::new([0.; 11520]),
            at: 0,
            end: 0,
        }
    }
}

impl Drop for Opus {
    fn drop(&mut self) {
        // SAFETY: Only this owner releases the handle, before _data drops.
        unsafe { op_free(self.file.as_ptr()) };
    }
}

impl Iterator for Opus {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        while self.at == self.end {
            // SAFETY: Exclusive access to the decoder and the entire output slice.
            let n = unsafe {
                op_read_float_stereo(
                    self.file.as_ptr(),
                    self.buffer.as_mut_ptr(),
                    self.buffer.len() as i32,
                )
            };
            if n == -3 {
                continue;
            } // OP_HOLE: discontinuity, resume at next packet.
            if n <= 0 {
                return None;
            }
            self.at = 0;
            self.end = 2 * n as usize;
        }
        self.at += 1;
        Some(self.buffer[self.at - 1])
    }
}

impl Source for Opus {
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
        (self.frames >= 0).then(|| Duration::from_secs_f64(self.frames as f64 / 48000.))
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), SeekError> {
        let frame = (pos.as_secs_f64() * 48000.).round() as i64;
        // SAFETY: The handle is exclusively borrowed and still owns its data.
        let result = unsafe { op_pcm_seek(self.file.as_ptr(), frame.min(self.frames.max(0))) };
        if result != 0 {
            return Err(SeekError::Other(std::sync::Arc::new(
                std::io::Error::other(format!("Opus seek failed ({result})")),
            )));
        }
        self.at = 0;
        self.end = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_decodes_and_seeks_without_replaying_buffered_samples() {
        // Synthetic 250 ms, 440 Hz test tone encoded as Ogg Opus.
        let bytes = Bytes::from_static(include_bytes!("../../dev/fixtures/test-tone.opus"));
        assert!(is_opus(&bytes));
        let mut source = open(bytes).unwrap();
        assert_eq!(source.total_duration(), Some(Duration::from_millis(250)));
        assert_eq!(source.channels().get(), 2);
        assert!(source.by_ref().take(512).any(|v| v.abs() > 0.01));
        source.try_seek(Duration::from_millis(150)).unwrap();
        assert_eq!(source.by_ref().count(), 9600);
        source.try_seek(Duration::ZERO).unwrap();
        assert_eq!(source.count(), 24000);
    }
}
