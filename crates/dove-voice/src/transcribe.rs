//! whisper.cpp transcription of the 16 kHz mono buffer.

use crate::level::{SILENCE_RMS, peak_rms};
use crate::SAMPLE_RATE;
use std::ffi::c_void;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperError, WhisperState};

/// whisper.cpp skips input shorter than a second; shorter buffers are padded
/// with silence up to this.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize * 11 / 10;
/// The window for the silence gate (30 ms).
const GATE_WINDOW: usize = SAMPLE_RATE as usize * 3 / 100;

pub(crate) struct Transcriber {
    state: WhisperState,
    threads: i32,
}

impl Transcriber {
    pub(crate) fn new(context: &WhisperContext) -> Result<Self, WhisperError> {
        // ggml gains little from hyper-threads: about one thread per core.
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let threads = (logical / 2).clamp(1, 8) as i32;
        Ok(Self { state: context.create_state()?, threads })
    }

    /// The text spoken in `audio` (16 kHz mono), or `None` if `abort`
    /// returned true while whisper ran.
    pub(crate) fn transcribe(&mut self, audio: &[f32], abort: &dyn Fn() -> bool) -> Result<Option<String>, WhisperError> {
        // Silence makes whisper hallucinate ("Thank you.", "you"): skip it.
        if peak_rms(audio, GATE_WINDOW) < SILENCE_RMS {
            return Ok(Some(String::new()));
        }
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.threads);
        params.set_language(Some("en"));
        params.set_no_timestamps(true);
        // Every pass sees the whole buffer, so no carried-over prompt.
        params.set_no_context(true);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        // `abort` lives on this frame for the whole `full` call below.
        let abort_ref: &&dyn Fn() -> bool = &abort;
        unsafe {
            params.set_abort_callback(Some(abort_trampoline));
            params.set_abort_callback_user_data(abort_ref as *const &dyn Fn() -> bool as *mut c_void);
        }

        let padded;
        let input = if audio.len() < MIN_SAMPLES {
            padded = [audio, &vec![0.0; MIN_SAMPLES - audio.len()]].concat();
            &padded[..]
        } else {
            audio
        };
        let result = self.state.full(params, input);
        if abort() {
            return Ok(None);
        }
        result?;
        let mut text = String::new();
        for segment in self.state.as_iter() {
            text.push_str(&segment.to_str_lossy()?);
        }
        Ok(Some(clean(&text)))
    }
}

unsafe extern "C" fn abort_trampoline(data: *mut c_void) -> bool {
    // SAFETY: `data` is the `&&dyn Fn` set in `transcribe`, alive for the call.
    let abort = unsafe { &*(data as *const &dyn Fn() -> bool) };
    abort()
}

/// Whisper's raw text as dictation: annotations for non-speech
/// ("[BLANK_AUDIO]", "(wind blowing)", "*cough*", "♪") removed, whitespace
/// collapsed.
pub(crate) fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut closing: Option<char> = None;
    for c in raw.chars() {
        match closing {
            Some(close) if c == close => closing = None,
            Some(_) => {},
            None => match c {
                '[' => closing = Some(']'),
                '(' => closing = Some(')'),
                '*' => closing = Some('*'),
                '♪' | '♫' => {},
                _ => out.push(c),
            },
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_drops_non_speech_annotations() {
        assert_eq!(clean(" [BLANK_AUDIO]"), "");
        assert_eq!(clean(" Hello there. (wind blowing) How are you?"), "Hello there. How are you?");
        assert_eq!(clean(" *cough* Okay,  so\n the plan"), "Okay, so the plan");
        assert_eq!(clean(" ♪ la la ♪ [Music]"), "la la");
        assert_eq!(clean(" And so, my fellow Americans"), "And so, my fellow Americans");
    }
}
