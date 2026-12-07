//! whisper.cpp transcription of a 16 kHz mono buffer.

use crate::level::{SILENCE_RMS, peak_rms};
use crate::SAMPLE_RATE;
use std::ffi::c_void;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperError, WhisperState};

/// whisper.cpp skips input shorter than a second; shorter buffers are padded
/// with silence up to this.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize * 11 / 10;
/// The window for the silence gate (30 ms).
const GATE_WINDOW: usize = SAMPLE_RATE as usize * 3 / 100;
/// whisper's encoder covers its 30 s window in 1500 positions, one per 20 ms
/// (320 samples).
const FULL_AUDIO_CTX: usize = 1500;

/// How [`Transcriber::transcribe`] decodes.
#[derive(Clone, Copy, Default)]
pub(crate) struct Pass<'a> {
    /// A partial: encode only as much of whisper's 30 s window as the audio
    /// fills, several times faster on short audio. It changes a word now and
    /// then ("ask" became "asked"), so final text keeps the full window.
    pub(crate) partial: bool,
    /// The text just before this audio (the previous chunk's), so wording
    /// carries across the cut.
    pub(crate) prompt: &'a str,
}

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
    /// returned true while whisper ran. Silence isn't skipped here: whisper
    /// makes words up from it ("Thank you.", "you"), so callers trim it off
    /// first (the VAD) or skip it ([`silent`]).
    pub(crate) fn transcribe(
        &mut self,
        audio: &[f32],
        pass: &Pass,
        abort: &dyn Fn() -> bool,
    ) -> Result<Option<String>, WhisperError> {
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_n_threads(self.threads);
        params.set_language(Some("en"));
        params.set_no_timestamps(true);
        // Nothing carried over from an earlier pass on this state: the text
        // before this audio comes in as the prompt.
        params.set_no_context(true);
        if !pass.prompt.is_empty() {
            params.set_initial_prompt(&pass.prompt.replace('\0', ""));
        }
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
        if pass.partial {
            params.set_audio_ctx(audio_ctx(input.len()) as i32);
        }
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

/// The encoder positions `samples` fill, with some margin, up to the full window.
fn audio_ctx(samples: usize) -> usize {
    (samples / 320 + 64).min(FULL_AUDIO_CTX)
}

/// No speech in `audio` by its loudness: the gate when there's no VAD.
pub(crate) fn silent(audio: &[f32]) -> bool {
    peak_rms(audio, GATE_WINDOW) < SILENCE_RMS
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

    #[test]
    fn a_partial_encodes_what_the_audio_fills() {
        assert_eq!(audio_ctx(MIN_SAMPLES), 55 + 64);
        assert_eq!(audio_ctx(10 * SAMPLE_RATE as usize), 500 + 64);
        assert_eq!(audio_ctx(29 * SAMPLE_RATE as usize), FULL_AUDIO_CTX);
        assert_eq!(audio_ctx(120 * SAMPLE_RATE as usize), FULL_AUDIO_CTX);
    }
}
