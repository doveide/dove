//! `transcribe.cpp` transcription of a 16 kHz mono buffer.

use crate::SAMPLE_RATE;
use crate::level::{SILENCE_RMS, peak_rms};
use transcribe_cpp::{
    CancelToken, Error, Feature, Model, RunExtension, RunOptions, Session, SessionOptions, TimestampKind, WhisperRunOptions,
};

/// Whisper skips or mis-decodes input shorter than a second; shorter buffers
/// are padded with silence up to this length.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize * 11 / 10;
/// The window for the silence gate (30 ms).
const GATE_WINDOW: usize = SAMPLE_RATE as usize * 3 / 100;

/// How [`Transcriber::transcribe`] decodes.
#[derive(Clone, Copy, Default)]
pub(crate) struct Pass<'a> {
    /// The text just before this audio (the previous chunk's), so wording
    /// carries across the cut when the loaded model supports prompting.
    pub(crate) prompt: &'a str,
}

pub(crate) struct Transcriber {
    session: Session,
    is_whisper: bool,
    supports_context_prompt: bool,
    language: Option<String>,
}

impl Transcriber {
    pub(crate) fn new(model: &Model) -> Result<Self, Error> {
        // ggml gains little from hyper-threads: about one thread per core.
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let n_threads = (logical / 2).clamp(1, 8) as i32;
        let session = model.session_with(&SessionOptions { n_threads, ..Default::default() })?;
        let is_whisper = model.arch() == "whisper";
        let supports_context_prompt = model.supports(Feature::ContextPrompt);
        let language = model.capabilities().ok().and_then(|caps| {
            if (!caps.supports_language_detect || caps.languages.len() == 1) && caps.languages.iter().any(|lang| lang == "en") {
                Some("en".to_string())
            } else {
                None
            }
        });
        Ok(Self { session, is_whisper, supports_context_prompt, language })
    }

    /// The text spoken in `audio` (16 kHz mono), or `None` if `cancel`
    /// triggered while decoding ran. Silence isn't skipped here: callers trim
    /// it off first (the VAD) or skip it ([`silent`]).
    pub(crate) fn transcribe(&mut self, audio: &[f32], pass: &Pass, cancel: &CancelToken) -> Result<Option<String>, Error> {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        self.session.set_cancel_token(cancel);
        let mut options = RunOptions { timestamps: TimestampKind::None, language: self.language.clone(), ..Default::default() };
        let prompt = pass.prompt.replace('\0', "");
        if !prompt.is_empty() {
            if self.is_whisper {
                options.family = Some(RunExtension::Whisper(WhisperRunOptions {
                    initial_prompt: Some(prompt),
                    condition_on_prev_tokens: Some(false),
                    ..Default::default()
                }));
            } else if self.supports_context_prompt {
                options.prompt = Some(prompt);
            }
        } else if self.is_whisper {
            options.family = Some(RunExtension::Whisper(WhisperRunOptions { condition_on_prev_tokens: Some(false), ..Default::default() }));
        }

        let padded;
        let input = if self.is_whisper && audio.len() < MIN_SAMPLES {
            padded = [audio, &vec![0.0; MIN_SAMPLES - audio.len()]].concat();
            &padded[..]
        } else {
            audio
        };
        let result = self.session.run(input, &options);
        self.session.clear_cancel_token();
        match result {
            Ok(transcript) => {
                if cancel.is_cancelled() {
                    Ok(None)
                } else {
                    Ok(Some(clean(&transcript.text)))
                }
            }
            Err(Error::Aborted { .. }) => Ok(None),
            Err(Error::InputTooShort(_)) => Ok(Some(String::new())),
            Err(Error::OutputRepetition { partial: Some(transcript), .. }) => {
                log::warn!("voice: transcription hit repetition guard; keeping partial transcript");
                Ok(Some(clean(&transcript.text)))
            }
            Err(Error::OutputTruncated { partial: Some(transcript), .. }) => {
                log::warn!("voice: transcription truncated; keeping partial transcript");
                Ok(Some(clean(&transcript.text)))
            }
            Err(e) => Err(e),
        }
    }
}

/// No speech in `audio` by its loudness: the gate when there's no VAD.
pub(crate) fn silent(audio: &[f32]) -> bool {
    peak_rms(audio, GATE_WINDOW) < SILENCE_RMS
}

/// Raw transcript text cleaned as dictation: annotations for non-speech
/// ("[BLANK_AUDIO]", "(wind blowing)", "*cough*", "♪") removed, whitespace
/// collapsed.
pub(crate) fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut closing: Option<char> = None;
    for c in raw.chars() {
        match closing {
            Some(close) if c == close => closing = None,
            Some(_) => {}
            None => match c {
                '[' => closing = Some(']'),
                '(' => closing = Some(')'),
                '*' => closing = Some('*'),
                '♪' | '♫' => {}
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
