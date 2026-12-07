//! Input level for the composer's waveform, and the silence gate in front of
//! the recognizer when there's no VAD.

/// Levels per second.
pub(crate) const LEVEL_RATE: u32 = 30;
/// The quietest level shown: anything this far below full scale is 0.
const FLOOR_DB: f32 = -60.0;
/// Peak loudness (RMS over 30 ms windows) below which a buffer is silence.
/// Room noise through a typical mic sits well under this; speech well above.
pub(crate) const SILENCE_RMS: f32 = 0.005;

/// An RMS amplitude as a 0..=1 level, linear in decibels from -60 dBFS
/// (0) to full scale (1), so quiet speech still moves the waveform.
pub(crate) fn level(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// The loudest `window`-sample RMS in `samples`.
pub(crate) fn peak_rms(samples: &[f32], window: usize) -> f32 {
    samples.chunks(window).map(rms).fold(0.0, f32::max)
}

/// Turns a stream of samples into one level per 1/30 s window.
pub(crate) struct LevelMeter {
    window: usize,
    sum_squares: f32,
    count: usize,
}

impl LevelMeter {
    pub(crate) fn new(sample_rate: u32) -> Self {
        Self { window: (sample_rate / LEVEL_RATE).max(1) as usize, sum_squares: 0.0, count: 0 }
    }

    /// Add samples, calling `emit` with each completed window's level.
    pub(crate) fn push(&mut self, samples: &[f32], mut emit: impl FnMut(f32)) {
        for &s in samples {
            self.sum_squares += s * s;
            self.count += 1;
            if self.count == self.window {
                emit(level((self.sum_squares / self.count as f32).sqrt()));
                self.sum_squares = 0.0;
                self.count = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn level_maps_decibels_onto_zero_to_one() {
        assert_eq!(level(0.0), 0.0);
        assert_eq!(level(1.0), 1.0);
        assert_eq!(level(2.0), 1.0);
        assert!((level(10f32.powf(-30.0 / 20.0)) - 0.5).abs() < 1e-4);
        assert!((level(10f32.powf(-45.0 / 20.0)) - 0.25).abs() < 1e-4);
        assert_eq!(level(10f32.powf(-70.0 / 20.0)), 0.0);
    }

    #[test]
    fn meter_emits_thirty_levels_a_second() {
        let mut meter = LevelMeter::new(16_000);
        let mut levels = Vec::new();
        // In uneven chunks, as the device delivers them.
        let tone: Vec<f32> = (0..16_000).map(|n| 0.5 * (TAU * 440.0 * n as f32 / 16_000.0).sin()).collect();
        for chunk in tone.chunks(441) {
            meter.push(chunk, |l| levels.push(l));
        }
        assert_eq!(levels.len(), 30);
        // A 0.5 sine has an RMS of 0.354, about -9 dBFS.
        for l in levels {
            assert!((l - level(0.5 / 2f32.sqrt())).abs() < 0.01, "{l}");
        }
    }

    #[test]
    fn silence_reads_zero_and_peak_finds_the_loud_part() {
        let mut meter = LevelMeter::new(16_000);
        let mut levels = Vec::new();
        meter.push(&[0.0; 1_600], |l| levels.push(l));
        assert_eq!(levels, [0.0; 3]);

        let mut buffer = vec![0.001f32; 16_000];
        assert!(peak_rms(&buffer, 480) < SILENCE_RMS);
        buffer[7_680..8_160].fill(0.2);
        assert!((peak_rms(&buffer, 480) - 0.2).abs() < 1e-6);
    }
}
