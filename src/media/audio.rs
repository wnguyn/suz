//! Audio playback: rodio owns the output device, a background thread owns
//! rodio, and the UI talks to it over a channel.
//!
//! Audio is downloaded as bytes by Tokio and handed to the rodio thread,
//! decoded with Symphonia (through rodio's `Decoder`) and played through a
//! `rodio::Player`. If no output device can be opened the thread falls back to
//! a real-time silent clock so the rest of the player (queue, seek bar,
//! auto-advance) keeps working on headless machines.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};

const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PlaybackState {
    Stopped = 0,
    Loading = 1,
    Playing = 2,
    Paused = 3,
    Error = 4,
}

impl PlaybackState {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => PlaybackState::Loading,
            2 => PlaybackState::Playing,
            3 => PlaybackState::Paused,
            4 => PlaybackState::Error,
            _ => PlaybackState::Stopped,
        }
    }
}

/// State written by the audio thread and polled by the UI.
pub struct SharedPlayback {
    state: AtomicU8,
    position_ms: AtomicU64,
    outstanding_seeks: AtomicU64,
    duration_ms: AtomicU64,
    token: AtomicU64,
    error: Mutex<Option<String>>,
}

impl SharedPlayback {
    fn new() -> Self {
        Self {
            state: AtomicU8::new(PlaybackState::Stopped as u8),
            position_ms: AtomicU64::new(0),
            outstanding_seeks: AtomicU64::new(0),
            duration_ms: AtomicU64::new(0),
            token: AtomicU64::new(0),
            error: Mutex::new(None),
        }
    }

    pub fn state(&self) -> PlaybackState {
        PlaybackState::from_u8(self.state.load(Ordering::Relaxed))
    }

    fn set_state(&self, state: PlaybackState) {
        self.state.store(state as u8, Ordering::Relaxed);
    }

    pub fn seeking(&self) -> bool {
        self.outstanding_seeks.load(Ordering::Acquire) != 0
    }

    pub fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms.load(Ordering::Relaxed))
    }

    fn set_position_ms(&self, position_ms: u64) {
        self.position_ms.store(position_ms, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms.load(Ordering::Relaxed))
    }

    fn set_duration_ms(&self, duration_ms: u64) {
        self.duration_ms.store(duration_ms, Ordering::Relaxed);
    }

    pub fn token(&self) -> u64 {
        self.token.load(Ordering::Relaxed)
    }

    fn set_token(&self, token: u64) {
        self.token.store(token, Ordering::Relaxed);
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }

    fn set_error(&self, error: Option<String>) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = error;
        }
    }
}

#[derive(Clone, Debug)]
pub enum AudioEvent {
    Started { token: u64 },
    Ended { token: u64 },
    Error { token: u64, message: String },
}

enum Command {
    Play {
        token: u64,
        bytes: bytes::Bytes,
        start_ms: u64,
        duration_ms: u64,
    },
    Pause,
    Resume,
    Stop,
    Seek {
        position_ms: u64,
    },
    SetVolume(f32),
}

enum Mode {
    Idle,
    Device {
        token: u64,
        duration_ms: u64,
        player: Player,
        bytes: bytes::Bytes,
    },
    Silent {
        token: u64,
        duration_ms: u64,
        base_ms: u64,
        anchor: Option<Instant>,
    },
}

impl Mode {
    fn active(&self) -> bool {
        !matches!(self, Mode::Idle)
    }
}

#[derive(Clone)]
pub struct AudioEngine {
    tx: Sender<Command>,
    shared: Arc<SharedPlayback>,
    device_available: bool,
}

impl AudioEngine {
    /// Start the audio thread. The returned receiver yields playback events.
    pub fn new() -> (Self, Receiver<AudioEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let shared = Arc::new(SharedPlayback::new());
        let thread_shared = shared.clone();
        let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_available = available.clone();
        std::thread::Builder::new()
            .name("suz-audio".into())
            .spawn(move || audio_thread(cmd_rx, event_tx, thread_shared, thread_available))
            .expect("spawn audio thread");
        let device_available = available.load(Ordering::Relaxed);
        (
            Self {
                tx: cmd_tx,
                shared,
                device_available,
            },
            event_rx,
        )
    }

    pub fn shared(&self) -> &Arc<SharedPlayback> {
        &self.shared
    }

    pub fn device_available(&self) -> bool {
        self.device_available
    }

    /// UI-initiated loading state, before bytes have reached the audio thread.
    pub fn mark_loading(&self, token: u64, duration_ms: u64, start_ms: u64) {
        self.shared.set_token(token);
        self.shared.set_duration_ms(duration_ms);
        self.shared.set_position_ms(start_ms);
        self.shared.set_error(None);
        self.shared.set_state(PlaybackState::Loading);
    }

    pub fn fail(&self, token: u64, message: String) {
        self.shared.set_token(token);
        self.shared.set_error(Some(message));
        self.shared.set_state(PlaybackState::Error);
    }

    pub fn play_bytes(&self, token: u64, bytes: bytes::Bytes, start_ms: u64, duration_ms: u64) {
        let _ = self.tx.send(Command::Play {
            token,
            bytes,
            start_ms,
            duration_ms,
        });
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Command::Pause);
    }

    pub fn resume(&self) {
        let _ = self.tx.send(Command::Resume);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop);
    }

    pub fn seek(&self, position_ms: u64) {
        self.shared.outstanding_seeks.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(Command::Seek { position_ms }).is_err() {
            self.shared
                .outstanding_seeks
                .fetch_sub(1, Ordering::Release);
        }
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.tx.send(Command::SetVolume(volume.clamp(0.0, 1.0)));
    }
}

fn wav_header_frames(data: &[u8]) -> Option<()> {
    // Only used to keep tests honest about non-empty input.
    data.windows(4).any(|w| w == b"data").then_some(())
}

fn audio_thread(
    rx: Receiver<Command>,
    events: Sender<AudioEvent>,
    shared: Arc<SharedPlayback>,
    device_available: Arc<std::sync::atomic::AtomicBool>,
) {
    let sink: Option<MixerDeviceSink> = match DeviceSinkBuilder::open_default_sink() {
        Ok(sink) => {
            device_available.store(true, Ordering::Relaxed);
            Some(sink)
        }
        Err(error) => {
            log::warn!("audio output unavailable, using silent playback clock: {error}");
            None
        }
    };

    let mut volume = 0.8_f32;
    let mut mode = Mode::Idle;
    let mut deferred = None;

    loop {
        let message = if deferred.is_some() {
            deferred.take()
        } else if mode.active() {
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        if let Some(mut command) = message {
            // A slow decoder can still leave several seeks queued. Collapse
            // only consecutive seeks; never cross a track or transport change.
            let mut seeks = 0;
            if matches!(command, Command::Seek { .. }) {
                seeks = 1;
                while let Ok(next) = rx.try_recv() {
                    if matches!(next, Command::Seek { .. }) {
                        seeks += 1;
                        command = next;
                    } else {
                        deferred = Some(next);
                        break;
                    }
                }
            }
            match command {
                Command::Play {
                    token,
                    bytes,
                    start_ms,
                    duration_ms,
                } => {
                    shared.set_token(token);
                    shared.set_error(None);
                    shared.set_position_ms(start_ms);
                    shared.set_duration_ms(duration_ms);
                    shared.set_state(PlaybackState::Loading);
                    // Drop the previous player first: dropping stops its sources.
                    mode = Mode::Idle;

                    if sink.is_none() {
                        shared.set_state(PlaybackState::Playing);
                        mode = Mode::Silent {
                            token,
                            duration_ms,
                            base_ms: start_ms.min(duration_ms.max(start_ms)),
                            anchor: Some(Instant::now()),
                        };
                        let _ = events.send(AudioEvent::Started { token });
                    } else {
                        let decoder = match crate::decoder::open(bytes.clone()) {
                            Ok(decoder) => decoder,
                            Err(error) => {
                                let message = format!("could not decode audio: {error}");
                                shared.set_error(Some(message.clone()));
                                shared.set_state(PlaybackState::Error);
                                let _ = events.send(AudioEvent::Error { token, message });
                                continue;
                            }
                        };
                        let decoder_duration = decoder
                            .total_duration()
                            .map(|d| d.as_millis() as u64)
                            .filter(|d| *d > 0);
                        // Trust the library metadata when it is present; WAV
                        // decoders know the physical stream length but test
                        // fixtures and transcoded streams can differ.
                        let duration_ms = if duration_ms > 0 {
                            duration_ms
                        } else {
                            decoder_duration.unwrap_or(0)
                        };
                        shared.set_duration_ms(duration_ms);
                        let player = Player::connect_new(sink.as_ref().unwrap().mixer());
                        player.set_volume(volume);
                        player.append(decoder);
                        if start_ms > 0 {
                            let _ = player.try_seek(Duration::from_millis(start_ms));
                        }
                        player.play();
                        mode = Mode::Device {
                            token,
                            duration_ms,
                            player,
                            bytes,
                        };
                        shared.set_state(PlaybackState::Playing);
                        shared.set_position_ms(start_ms);
                        let _ = events.send(AudioEvent::Started { token });
                    }
                }
                Command::Pause => match &mut mode {
                    Mode::Device { player, .. } => {
                        player.pause();
                        shared.set_state(PlaybackState::Paused);
                    }
                    Mode::Silent {
                        base_ms,
                        anchor,
                        token,
                        duration_ms,
                    } => {
                        let now_ms = silent_position(*base_ms, *anchor);
                        *base_ms = now_ms.min(*duration_ms);
                        *anchor = None;
                        let _ = token;
                        shared.set_position_ms(*base_ms);
                        shared.set_state(PlaybackState::Paused);
                    }
                    Mode::Idle => {}
                },
                Command::Resume => match &mut mode {
                    Mode::Device { player, .. } => {
                        player.play();
                        shared.set_state(PlaybackState::Playing);
                    }
                    Mode::Silent {
                        base_ms,
                        anchor,
                        duration_ms,
                        ..
                    } => {
                        if base_ms >= duration_ms && *duration_ms > 0 {
                            *base_ms = 0;
                        }
                        *anchor = Some(Instant::now());
                        shared.set_state(PlaybackState::Playing);
                    }
                    Mode::Idle => {}
                },
                Command::Stop => {
                    mode = Mode::Idle;
                    shared.set_position_ms(0);
                    shared.set_state(PlaybackState::Stopped);
                }
                Command::Seek { position_ms } => match &mut mode {
                    Mode::Device {
                        player,
                        duration_ms,
                        bytes,
                        ..
                    } => {
                        let target = position_ms.min(*duration_ms);
                        let was_paused = player.is_paused();
                        let seeked_directly = if was_paused {
                            false
                        } else {
                            player.try_seek(Duration::from_millis(target)).is_ok()
                        };
                        if seeked_directly {
                            shared.set_position_ms(target);
                        } else if let Some(sink) = sink.as_ref() {
                            // Formats such as MP3 can be forward-seek-only.
                            // Rebuild from retained bytes and move forward
                            // from the start to the requested position. Update
                            // the clock first so the UI responds immediately.
                            shared.set_position_ms(target);
                            if let Ok(decoder) = crate::decoder::open(bytes.clone()) {
                                let fresh = Player::connect_new(sink.mixer());
                                fresh.set_volume(volume);
                                fresh.append(decoder);
                                fresh.play();
                                if target > 0 {
                                    let _ = fresh.try_seek(Duration::from_millis(target));
                                }
                                if was_paused {
                                    fresh.pause();
                                }
                                *player = fresh;
                            }
                        }
                    }
                    Mode::Silent {
                        base_ms,
                        anchor,
                        duration_ms,
                        ..
                    } => {
                        let target = position_ms.min(*duration_ms);
                        *base_ms = target;
                        if anchor.is_some() {
                            *anchor = Some(Instant::now());
                        }
                        shared.set_position_ms(target);
                    }
                    Mode::Idle => {}
                },
                Command::SetVolume(value) => {
                    volume = value;
                    if let Mode::Device { player, .. } = &mode {
                        player.set_volume(volume);
                    }
                }
            }
            // Publish the new clock before allowing the UI to read it again.
            // One completed seek also acknowledges any targets it superseded.
            if seeks > 0 {
                shared.outstanding_seeks.fetch_sub(seeks, Ordering::Release);
            }
        }

        // Advance clocks / detect end of stream.
        let mut ended: Option<(u64, u64)> = None;
        match &mut mode {
            Mode::Device {
                token,
                duration_ms,
                player,
                ..
            } => {
                if player.empty() {
                    ended = Some((*token, *duration_ms));
                } else if shared.state() == PlaybackState::Playing {
                    let pos = player.get_pos().as_millis() as u64;
                    shared.set_position_ms(pos);
                }
            }
            Mode::Silent {
                token,
                duration_ms,
                base_ms,
                anchor,
            } => {
                if anchor.is_some() {
                    let pos = silent_position(*base_ms, *anchor);
                    shared.set_position_ms(pos);
                    if pos >= *duration_ms {
                        ended = Some((*token, *duration_ms));
                    }
                }
            }
            Mode::Idle => {}
        }
        if let Some((token, duration_ms)) = ended {
            mode = Mode::Idle;
            shared.set_position_ms(duration_ms);
            shared.set_state(PlaybackState::Stopped);
            let _ = events.send(AudioEvent::Ended { token });
        }
    }
}

fn silent_position(base_ms: u64, anchor: Option<Instant>) -> u64 {
    base_ms + anchor.map_or(0, |t| t.elapsed().as_millis() as u64)
}

/// Generate a small mono PCM WAV (sine wave) for tests and offline checks.
pub fn tone_wav(frequency_hz: f32, duration_ms: u32, sample_rate: u32) -> Vec<u8> {
    let samples = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    let data_len = (samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / sample_rate as f32;
        let sample = (t * frequency_hz * std::f32::consts::TAU).sin() * 0.15;
        out.extend_from_slice(&((sample * i16::MAX as f32) as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_clock_reaches_end_and_reports_events() {
        let wav = tone_wav(440.0, 220, 8000);
        assert!(wav_header_frames(&wav).is_some());
        // No device is needed for this test: without one the engine uses the
        // silent clock, and with one it decodes the same WAV.
        let (engine, events) = AudioEngine::new();
        engine.mark_loading(7, 220, 0);
        engine.play_bytes(7, wav.into(), 0, 220);
        let started = events.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(started, AudioEvent::Started { token: 7 }));
        let ended = events.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(matches!(ended, AudioEvent::Ended { token: 7 }));
        assert_eq!(engine.shared().state(), PlaybackState::Stopped);
        assert!(engine.shared().position() >= Duration::from_millis(200));
    }

    #[test]
    fn pause_and_seek_keep_the_clock_coherent() {
        let (engine, events) = AudioEngine::new();
        engine.play_bytes(9, tone_wav(330.0, 500, 8000).into(), 0, 500);
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(3)).unwrap(),
            AudioEvent::Started { token: 9 }
        ));
        std::thread::sleep(Duration::from_millis(60));
        engine.pause();
        std::thread::sleep(Duration::from_millis(40));
        let paused_at = engine.shared().position();
        assert_eq!(engine.shared().state(), PlaybackState::Paused);
        std::thread::sleep(Duration::from_millis(80));
        let still = engine.shared().position();
        assert!(still.abs_diff(paused_at) < Duration::from_millis(8));
        engine.seek(300);
        engine.seek(100);
        engine.seek(420);
        let deadline = Instant::now() + Duration::from_secs(2);
        while engine.shared().seeking() {
            assert!(Instant::now() < deadline, "seek acknowledgement timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(engine.shared().position(), Duration::from_millis(420));
        engine.resume();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(3)).unwrap(),
            AudioEvent::Ended { token: 9 }
        ));
    }
}
