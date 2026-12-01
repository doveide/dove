//! Microphone audio to whisper's input: interleaved device frames down-mixed
//! to mono, then a streaming windowed-sinc resampler to 16 kHz.

use cpal::{FromSample, Sample};

/// Zero crossings of the sinc on each side of the centre tap.
const ZERO_CROSSINGS: usize = 16;
/// Kernel table entries per zero crossing (linearly interpolated between).
const TABLE_RESOLUTION: usize = 128;
/// The pass band ends this far below the lower of the two Nyquist rates,
/// leaving the window room for its transition band.
const ROLLOFF: f64 = 0.92;

/// Average the channels of interleaved frames into `out` (appended), as f32.
pub(crate) fn downmix<T>(interleaved: &[T], channels: usize, out: &mut Vec<f32>)
where
    T: Sample,
    f32: FromSample<T>,
{
    if channels <= 1 {
        out.extend(interleaved.iter().map(|&s| f32::from_sample(s)));
        return;
    }
    let scale = 1.0 / channels as f32;
    out.extend(interleaved.chunks_exact(channels).map(|frame| frame.iter().map(|&s| f32::from_sample(s)).sum::<f32>() * scale));
}

/// A streaming mono resampler: feed it chunks of any size and the output is
/// the same as resampling the whole signal at once.
///
/// Each output sample is the band-limited interpolation of the input at its
/// exact (fractional) time, with a Blackman-windowed sinc whose cutoff sits
/// below the lower Nyquist rate, so downsampling doesn't alias.
pub(crate) struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Cutoff as a fraction of the input Nyquist rate (≤ 1).
    cutoff: f64,
    /// The kernel's half width, in input samples.
    half_width: f64,
    /// Windowed sinc at `TABLE_RESOLUTION` points per zero crossing.
    table: Vec<f32>,
    /// Input not yet consumed, starting with zero padding.
    history: Vec<f32>,
    /// The next output's time, as an index into `history`.
    position: f64,
    /// Equal rates: no filtering, samples pass through.
    passthrough: bool,
}

impl Resampler {
    pub(crate) fn new(input_rate: u32, output_rate: u32) -> Self {
        let step = f64::from(input_rate) / f64::from(output_rate);
        let cutoff = ROLLOFF * (f64::from(output_rate) / f64::from(input_rate)).min(1.0);
        let half_width = ZERO_CROSSINGS as f64 / cutoff;
        let len = ZERO_CROSSINGS * TABLE_RESOLUTION;
        // One guard entry past the end so interpolation never reads out of bounds.
        let table = (0..=len + 1)
            .map(|i| {
                let x = i as f64 / TABLE_RESOLUTION as f64;
                if x >= ZERO_CROSSINGS as f64 { 0.0 } else { (sinc(x) * blackman(x / ZERO_CROSSINGS as f64)) as f32 }
            })
            .collect();
        // Zeros before the first sample, so the first output has a full window.
        let pad = half_width.ceil() as usize;
        Self { step, cutoff, half_width, table, history: vec![0.0; pad], position: pad as f64, passthrough: input_rate == output_rate }
    }

    /// Resample `input` (mono), appending to `out`.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        self.history.extend_from_slice(input);
        // An output needs every input up to `position + half_width`.
        let available = self.history.len() as f64 - 1.0;
        while self.position + self.half_width <= available {
            out.push(self.interpolate(self.position));
            self.position += self.step;
        }
        let consumed = (self.position - self.half_width).floor().max(0.0) as usize;
        self.history.drain(..consumed);
        self.position -= consumed as f64;
    }

    fn interpolate(&self, at: f64) -> f32 {
        let first = (at - self.half_width).ceil() as usize;
        let last = (at + self.half_width).floor() as usize;
        let mut sum = 0.0f32;
        for (k, &sample) in self.history[first..=last].iter().enumerate() {
            sum += sample * self.kernel(at - (first + k) as f64);
        }
        sum * self.cutoff as f32
    }

    /// The windowed sinc at `t` input samples from the centre (unscaled).
    fn kernel(&self, t: f64) -> f32 {
        let index = t.abs() * self.cutoff * TABLE_RESOLUTION as f64;
        let i = index as usize;
        if i >= ZERO_CROSSINGS * TABLE_RESOLUTION {
            return 0.0;
        }
        let frac = (index - i as f64) as f32;
        self.table[i] + (self.table[i + 1] - self.table[i]) * frac
    }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// The Blackman window's right half, `x` in `[0, 1]`.
fn blackman(x: f64) -> f64 {
    let px = std::f64::consts::PI * x;
    0.42 + 0.5 * px.cos() + 0.08 * (2.0 * px).cos()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine(rate: u32, hz: f32, amplitude: f32, len: usize) -> Vec<f32> {
        (0..len).map(|n| amplitude * (TAU * hz * n as f32 / rate as f32).sin()).collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    fn resample_all(input_rate: u32, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        Resampler::new(input_rate, 16_000).process(input, &mut out);
        out
    }

    #[test]
    fn downsampling_keeps_the_signal_in_time_and_amplitude() {
        for rate in [48_000, 44_100, 22_050] {
            let input = sine(rate, 440.0, 0.5, rate as usize);
            let out = resample_all(rate, &input);
            let expected = sine(16_000, 440.0, 0.5, out.len());
            // Skip the edges, where the window reaches past the signal.
            let worst = out[200..out.len() - 200]
                .iter()
                .zip(&expected[200..])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(worst < 0.01, "{rate} Hz: worst error {worst}");
        }
    }

    #[test]
    fn output_length_follows_the_rate_ratio() {
        for (rate, len) in [(48_000u32, 48_000usize), (44_100, 44_100), (8_000, 8_000), (96_000, 9_600)] {
            let out = resample_all(rate, &vec![0.0; len]);
            let expected = len as f64 * 16_000.0 / rate as f64;
            // Only the last half window is held back for the next chunk.
            let held = ZERO_CROSSINGS as f64 / (ROLLOFF * (16_000.0 / rate as f64).min(1.0)) * 16_000.0 / rate as f64;
            assert!((out.len() as f64 - expected).abs() <= held + 2.0, "{rate} Hz: {} samples, expected about {expected}", out.len());
        }
    }

    #[test]
    fn content_above_the_new_nyquist_rate_is_filtered_out() {
        let input = sine(48_000, 12_000.0, 0.5, 48_000);
        let out = resample_all(48_000, &input);
        let level = rms(&out[200..out.len() - 200]);
        assert!(level < 0.005, "aliased tone left at rms {level}");
    }

    #[test]
    fn upsampling_interpolates_smoothly() {
        let input = sine(8_000, 300.0, 0.5, 8_000);
        let out = resample_all(8_000, &input);
        let expected = sine(16_000, 300.0, 0.5, out.len());
        let worst = out[200..out.len() - 200].iter().zip(&expected[200..]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 0.01, "worst error {worst}");
    }

    #[test]
    fn chunked_input_matches_one_shot() {
        let input = sine(44_100, 1_000.0, 0.8, 44_100);
        let whole = resample_all(44_100, &input);
        let mut resampler = Resampler::new(44_100, 16_000);
        let mut chunked = Vec::new();
        let mut rest = &input[..];
        for size in [1usize, 7, 480, 441, 1024, 3, 4410].iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (chunk, tail) = rest.split_at((*size).min(rest.len()));
            resampler.process(chunk, &mut chunked);
            rest = tail;
        }
        assert_eq!(whole.len(), chunked.len());
        let worst = whole.iter().zip(&chunked).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-5, "chunking changed the output by {worst}");
    }

    #[test]
    fn equal_rates_pass_through() {
        let input = sine(16_000, 440.0, 0.5, 1_000);
        assert_eq!(resample_all(16_000, &input), input);
    }

    #[test]
    fn downmix_averages_channels_and_converts_formats() {
        let mut out = Vec::new();
        downmix(&[1.0f32, 0.0, 0.5, 0.5], 2, &mut out);
        assert_eq!(out, [0.5, 0.5]);

        out.clear();
        downmix(&[i16::MAX, i16::MAX, 0, 0, i16::MIN, 0], 3, &mut out);
        assert_eq!(out.len(), 2);
        assert!((out[0] - 2.0 / 3.0).abs() < 1e-3);
        assert!((out[1] + 1.0 / 3.0).abs() < 1e-3);

        out.clear();
        downmix(&[0.25f32, -0.25], 1, &mut out);
        assert_eq!(out, [0.25, -0.25]);
    }
}
