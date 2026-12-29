//! Bounded decode-ahead for complete tracks. Both sides of a transition
//! present the same format to Rodio, even when the recordings differ.
use rodio::conversions::{ChannelCountConverter, SampleRateConverter};
use rodio::{ChannelCount, SampleRate, Source};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Format(pub ChannelCount, pub SampleRate);

pub(super) struct Pcm {
    format: Format,
    duration: Option<Duration>,
    current: std::vec::IntoIter<f32>,
    blocks: Receiver<Vec<f32>>,
    padding: usize,
}

impl Pcm {
    pub(super) fn open(
        bytes: bytes::Bytes,
        start_ms: u64,
        format: Format,
    ) -> anyhow::Result<Self> {
        let mut decoder = crate::decoder::open(bytes)?;
        let duration = decoder.total_duration();
        if start_ms > 0 {
            decoder.try_seek(Duration::from_millis(start_ms))?;
        }
        let Format(channels, rate) = format;
        // Symphonia reports a span per packet. Resetting interpolation at
        // every span introduces phase jumps when source and device rates
        // differ. Keep one converter for the entire fixed-format recording.
        let input_channels = decoder.channels();
        let input_rate = decoder.sample_rate();
        let converted = SampleRateConverter::new(decoder, input_rate, rate, input_channels);
        let mut source = ChannelCountConverter::new(converted, input_channels, channels).peekable();
        let block = (rate.get() as usize / 20).max(1) * channels.get() as usize;
        // Prime 250 ms on the control thread before publishing a player.
        // A prepared track can then start without waking a decoder first.
        let first: Vec<_> = source.by_ref().take(block * 5).collect();
        let (tx, blocks) = mpsc::sync_channel(8);
        if source.peek().is_some() {
            std::thread::Builder::new().name("suz-pcm".into()).spawn(move || {
                loop {
                    let samples: Vec<_> = source.by_ref().take(block).collect();
                    if samples.is_empty() || tx.send(samples).is_err() {
                        break;
                    }
                }
            })?;
        }
        Ok(Self {
            format,
            duration,
            current: first.into_iter(),
            blocks,
            padding: 0,
        })
    }
}

impl Iterator for Pcm {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if let Some(sample) = self.current.next() {
            return Some(sample);
        }
        if self.padding > 0 {
            self.padding -= 1;
            return Some(0.);
        }
        match self.blocks.try_recv() {
            Ok(block) => {
                self.current = block.into_iter();
                self.current.next()
            }
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => {
                // Never wait or split a frame in the output callback.
                self.padding = self.channels().get() as usize - 1;
                Some(0.)
            }
        }
    }
}

impl Source for Pcm {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.format.0
    }
    fn sample_rate(&self) -> SampleRate {
        self.format.1
    }
    fn total_duration(&self) -> Option<Duration> {
        self.duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_stays_in_phase_across_packets_and_worker_blocks() {
        let bytes = super::super::audio::tone_wav(440., 1000, 44100);
        let format = Format(2.try_into().unwrap(), 48000.try_into().unwrap());
        let pcm = Pcm::open(bytes.into(), 0, format).unwrap();
        // Drain without a real-time device so test speed cannot cause an underrun.
        let samples: Vec<_> = pcm.current.chain(pcm.blocks.into_iter().flatten()).collect();
        assert_eq!(samples.len(), 96000);
        for (frame, pair) in samples.chunks_exact(2).enumerate() {
            let expected = (frame as f32 * 440. * std::f32::consts::TAU / 48000.).sin() * 0.15;
            assert_eq!(pair[0], pair[1]);
            assert!((pair[0] - expected).abs() < 0.001, "drift at frame {frame}");
        }
    }
}
