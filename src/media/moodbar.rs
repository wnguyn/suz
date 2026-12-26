//! Per-track moodbar data: the track is split into half-second cells and each
//! cell gets a colour derived from its chroma (the 12 pitch classes) and
//! timbre (spectral centroid, flatness and high-frequency ratio). This mirrors
//! the moodbars in Strawberry/Amarok, computed locally from the streamed audio
//! and cached in SQLite. Subsonic/OpenSubsonic has no standard moodbar API, so
//! local analysis is the reliable option that works with every server.

use bytes::Bytes;
use std::f32::consts::TAU;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoodbarCell {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub amp: u8,
}

impl MoodbarCell {
    pub fn color_hex(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    pub fn amplitude(self) -> f32 {
        self.amp as f32 / 255.0
    }
}

pub fn encode_cells(cells: &[MoodbarCell]) -> Vec<u8> {
    let mut out = Vec::with_capacity(cells.len() * 4);
    for cell in cells {
        out.extend_from_slice(&[cell.r, cell.g, cell.b, cell.amp]);
    }
    out
}

pub fn decode_cells(bytes: &[u8]) -> Vec<MoodbarCell> {
    bytes
        .chunks_exact(4)
        .map(|chunk| MoodbarCell {
            r: chunk[0],
            g: chunk[1],
            b: chunk[2],
            amp: chunk[3],
        })
        .collect()
}

fn hash64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn seed_from_text(text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        h ^= byte as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(1.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h * 6.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    (
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Immediate placeholder used while the real analysis runs in the background
/// (or if decoding fails). Deterministic per track.
pub fn fallback_moodbar(duration_ms: u64, seed: &str) -> Vec<MoodbarCell> {
    let cell_seconds = 0.5_f32;
    let count = (((duration_ms as f32 / 1000.0) / cell_seconds).ceil() as usize).clamp(1, 4000);
    let base = seed_from_text(seed);
    let mut cells = Vec::with_capacity(count);
    let mut hue = (base & 0xffff) as f32 / 65535.0;
    for i in 0..count {
        let n = hash64(base.wrapping_add(i as u64 * 0x9e37_79b9));
        let nf = (n & 0xffff) as f32 / 65535.0;
        let n2 = ((n >> 16) & 0xffff) as f32 / 65535.0;
        if i % 3 == 0 {
            hue = (hue + 0.035 + 0.05 * nf).fract();
        }
        let sat = 0.36 + 0.26 * n2;
        let light = 0.42 + 0.16 * nf;
        let (r, g, b) = hsl_to_rgb(hue, sat, light);
        let amp = (0.32 + 0.58 * (0.5 + 0.5 * (i as f32 * 0.31).sin() * n2)).clamp(0.18, 1.0);
        cells.push(MoodbarCell {
            r,
            g,
            b,
            amp: (amp * 255.0).round() as u8,
        });
    }
    postprocess_cells(&mut cells);
    cells
}

const N: usize = 1024;
static WINDOW: std::sync::LazyLock<[f32; N]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|i| 0.5 - 0.5 * (TAU * i as f32 / (N - 1) as f32).cos())
});
static ROOTS: std::sync::LazyLock<[(f32, f32); N / 2]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|k| (-TAU * k as f32 / N as f32).sin_cos()));

// Windowed input is already bit-reversed. Reuse the same roots at every stage.
fn fft(re: &mut [f32; N], im: &mut [f32; N]) {
    let roots = &*ROOTS;
    let mut len = 2;
    while len <= N {
        let stride = N / len;
        for start in (0..N).step_by(len) {
            let half = len / 2;
            for k in 0..half {
                let (wi, wr) = roots[k * stride];
                let u_r = re[start + k];
                let u_i = im[start + k];
                let v_r = re[start + k + half] * wr - im[start + k + half] * wi;
                let v_i = re[start + k + half] * wi + im[start + k + half] * wr;
                re[start + k] = u_r + v_r;
                im[start + k] = u_i + v_i;
                re[start + k + half] = u_r - v_r;
                im[start + k + half] = u_i - v_i;
            }
        }
        len <<= 1;
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let delta = max - min;
    if delta < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let h = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } / 6.0;
    (h.rem_euclid(1.0), s, l)
}

/// Sharpen the moodbar: smooth neighbouring cells into broader colour bands
/// (with quantised hue/saturation/lightness so sections read as blocks), then
/// normalise loudness and add a small deterministic jaggedness to the height.
fn postprocess_cells(cells: &mut [MoodbarCell]) {
    let n = cells.len();
    if n == 0 {
        return;
    }
    let amps: Vec<f32> = cells.iter().map(|c| c.amplitude()).collect();
    let min_amp = amps.iter().cloned().fold(f32::MAX, f32::min);
    let max_amp = amps.iter().cloned().fold(f32::MIN, f32::max);
    let range = max_amp - min_amp;
    let hsl: Vec<(f32, f32, f32)> = cells.iter().map(|c| rgb_to_hsl(c.r, c.g, c.b)).collect();
    let radius = 12_isize;
    let max_weight = (radius + 1) as f32;
    let weights = |d: isize| max_weight - d.abs() as f32;
    for i in 0..n {
        let (mut x, mut y, mut sat, mut light, mut total_w) =
            (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        for d in -radius..=radius {
            let j = (i as isize + d).rem_euclid(n as isize) as usize;
            let w = weights(d);
            let (h, s, l) = hsl[j];
            let angle = h * TAU;
            x += w * angle.cos();
            y += w * angle.sin();
            sat += w * s;
            light += w * l;
            total_w += w;
        }
        let hue = (y.atan2(x) / TAU).rem_euclid(1.0);
        let sat = sat / total_w;
        let light = light / total_w;
        // 10 hue bands, 6 saturation/lightness steps — broad similar-section
        // colour blocks rather than noisy rapid stripes.
        let hue = (hue * 10.0).round() / 10.0;
        let sat = ((sat * 6.0).round() / 6.0).clamp(0.25, 0.78);
        let light = ((light * 6.0).round() / 6.0).clamp(0.33, 0.68);
        let (r, g, b) = hsl_to_rgb(hue, sat, light);
        let base = if range > 0.06 {
            0.16 + 0.84 * ((amps[i] - min_amp) / range).powf(0.82)
        } else {
            amps[i]
        };
        let n_hash = (hash64(0x9e37_79b9 ^ i as u64) & 0xffff) as f32 / 65535.0;
        let jag = 0.88 + 0.20 * n_hash;
        let amp = (base * jag).clamp(0.12, 1.0);
        cells[i] = MoodbarCell {
            r,
            g,
            b,
            amp: (amp * 255.0).round() as u8,
        };
    }
}

fn analyse_cell(samples: &[f32], rate: f32) -> MoodbarCell {
    if samples.is_empty() {
        return MoodbarCell {
            r: 28,
            g: 30,
            b: 36,
            amp: 40,
        };
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    let rms = (sum_sq / samples.len() as f32).sqrt();
    let amp = ((rms * 6.0).sqrt()).clamp(0.18, 1.0);
    if rms < 0.00025 {
        return MoodbarCell {
            r: 26,
            g: 28,
            b: 34,
            amp: (amp * 255.0).round() as u8,
        };
    }

    let frames = samples.len().div_ceil(N);
    let mut power = [0.0_f32; N / 2];
    let window = &*WINDOW;
    for frame in samples.chunks(N) {
        let mut re = [0.0_f32; N];
        let mut im = [0.0_f32; N];
        for (i, &sample) in frame.iter().enumerate() {
            let j = i.reverse_bits() >> (usize::BITS - N.ilog2());
            re[j] = sample * window[i];
        }
        fft(&mut re, &mut im);
        for k in 0..N / 2 {
            power[k] += re[k] * re[k] + im[k] * im[k];
        }
    }
    for value in &mut power {
        *value = (*value / frames as f32).sqrt();
    }

    let mut chroma = [0.0_f32; 12];
    let mut total_mag = 0.0_f32;
    let mut weighted_freq = 0.0_f32;
    let mut high_mag = 0.0_f32;
    let mut log_sum = 0.0_f32;
    let mut bins = 0usize;
    let bin_hz = rate / N as f32;
    for (k, &mag) in power.iter().enumerate().skip(1) {
        let freq = k as f32 * bin_hz;
        if !(60.0..=4000.0).contains(&freq) {
            continue;
        }
        total_mag += mag;
        weighted_freq += mag * freq;
        if freq > 1600.0 {
            high_mag += mag;
        }
        log_sum += (mag + 1e-7).ln();
        bins += 1;
        if (65.0..=2400.0).contains(&freq) {
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let pc = (midi.round() as i32).rem_euclid(12) as usize;
            chroma[pc] += mag;
        }
    }
    if total_mag <= 1e-8 || bins == 0 {
        return MoodbarCell {
            r: 26,
            g: 28,
            b: 34,
            amp: (amp * 255.0).round() as u8,
        };
    }
    let centroid = weighted_freq / total_mag;
    let c_norm = ((centroid - 80.0) / (3200.0 - 80.0)).clamp(0.0, 1.0);
    let high_ratio = (high_mag / total_mag).clamp(0.0, 1.0);
    let geom = (log_sum / bins as f32).exp();
    let arith = total_mag / bins as f32;
    let flatness = (geom / (arith + 1e-7)).clamp(0.0, 1.0);

    // Chroma: pitch-class strength.
    let chroma_sum: f32 = chroma.iter().sum();
    let chroma_strength = if chroma_sum > 1e-8 {
        (chroma.iter().cloned().fold(0.0_f32, f32::max) / chroma_sum).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (mut x, mut y) = (0.0_f32, 0.0_f32);
    if chroma_sum > 1e-8 {
        for (pc, &weight) in chroma.iter().enumerate() {
            let angle = pc as f32 / 12.0 * TAU;
            x += weight * angle.cos();
            y += weight * angle.sin();
        }
    }
    let mut hue = if x.abs() + y.abs() > 1e-6 {
        y.atan2(x) / TAU
    } else {
        0.55
    };
    hue = (hue + 0.07 * (c_norm - 0.5) + 0.04 * (high_ratio - 0.3)).rem_euclid(1.0);
    let saturation = (0.32 + 0.36 * chroma_strength + 0.12 * flatness).clamp(0.25, 0.78);
    let lightness =
        (0.40 + 0.22 * c_norm + 0.10 * (1.0 - high_ratio) + 0.05 * flatness).clamp(0.33, 0.68);
    let (r, g, b) = hsl_to_rgb(hue, saturation, lightness);
    MoodbarCell {
        r,
        g,
        b,
        amp: (amp * 255.0).round() as u8,
    }
}

/// Decode the streamed track and build one moodbar cell per half second.
/// Falls back to deterministic cells if the bytes cannot be decoded.
#[cfg(test)]
fn analyze_moodbar(bytes: Bytes, duration_ms: u64, seed: &str) -> Vec<MoodbarCell> {
    analyze_until(bytes, duration_ms, seed, || false)
}

pub fn analyze_until(
    bytes: Bytes,
    duration_ms: u64,
    seed: &str,
    cancelled: impl Fn() -> bool,
) -> Vec<MoodbarCell> {
    if cancelled() {
        return Vec::new();
    }
    let decoder = match crate::decoder::open(bytes) {
        Ok(decoder) => decoder,
        Err(_) => return Vec::new(),
    };
    let channels = decoder.channels().get() as usize;
    let channels = channels.max(1);
    let sample_rate = decoder.sample_rate().get() as f32;
    if sample_rate <= 0.0 {
        return Vec::new();
    }
    let target_rate = 11025.0_f32;
    let decimation = ((sample_rate / target_rate).floor() as usize).max(1);
    let effective_rate = sample_rate / decimation as f32;
    let cell_len = ((effective_rate * 0.5).round() as usize).max(128);

    let mut cells = Vec::new();
    let mut buffer = Vec::with_capacity(cell_len + 1024);
    let mut channel_sum = 0.0_f32;
    let mut channel_count = 0usize;
    let mut decim_counter = 0usize;
    for sample in decoder {
        channel_sum += sample;
        channel_count += 1;
        if channel_count < channels {
            continue;
        }
        let mono = channel_sum / channels as f32;
        channel_sum = 0.0;
        channel_count = 0;
        if decim_counter == 0 {
            buffer.push(mono);
            if buffer.len() >= cell_len {
                if cancelled() {
                    return Vec::new();
                }
                cells.push(analyse_cell(&buffer, effective_rate));
                buffer.clear();
                if cells.len() >= 4000 {
                    break;
                }
            }
        }
        decim_counter += 1;
        if decim_counter >= decimation {
            decim_counter = 0;
        }
    }
    if buffer.len() > cell_len / 3 {
        cells.push(analyse_cell(&buffer, effective_rate));
    }
    if cells.is_empty() {
        Vec::new()
    } else {
        postprocess_cells(&mut cells);
        cells
    }
}

/// Convenience for tests/UI: half-second cell count for a duration.
pub fn cell_count(duration_ms: u64) -> usize {
    (((duration_ms as f32 / 1000.0) / 0.5).ceil() as usize).clamp(1, 4000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_constant_input_has_only_dc() {
        let mut re = [1.0; N];
        let mut im = [0.0; N];
        fft(&mut re, &mut im);
        assert_eq!(re[0], N as f32);
        assert!(re[1..].iter().chain(&im).all(|v| v.abs() < 1e-5));
    }

    #[test]
    fn cells_roundtrip_through_bytes() {
        let cells = fallback_moodbar(3_000, "track-1");
        assert_eq!(cells.len(), 6);
        let bytes = encode_cells(&cells);
        assert_eq!(bytes.len(), 24);
        assert_eq!(decode_cells(&bytes), cells);
    }

    #[test]
    fn tone_produces_colored_cells() {
        let wav = crate::audio::tone_wav(440.0, 1600, 11025);
        let cells = analyze_moodbar(wav.into(), 1600, "tone");
        assert_eq!(cells.len(), 3);
        assert!(cells.iter().all(|c| c.amp > 0));
        // A pure tone has strong chroma; the cells should not be flat grey.
        assert!(cells.iter().any(|c| c.r != c.g || c.g != c.b));
    }

    #[test]
    fn cancelled_analysis_discards_partial_cells() {
        let wav = crate::audio::tone_wav(440., 1800, 8000);
        let checks = std::cell::Cell::new(0);
        let cells = analyze_until(wav.into(), 1800, "cancel", || {
            checks.set(checks.get() + 1);
            checks.get() >= 3
        });
        assert!(cells.is_empty());
        assert_eq!(checks.get(), 3);
    }

    #[test]
    fn invalid_data_returns_empty() {
        let cells = analyze_moodbar(Bytes::from_static(b"not audio"), 2000, "bad");
        assert!(cells.is_empty());
    }
}
