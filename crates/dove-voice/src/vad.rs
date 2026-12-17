//! Where the speech is: Silero VAD (via `transcribe.cpp`) finds it, [`cut`]
//! decides where a chunk of the recording ends (at a pause), and [`span`]
//! trims the silence off what gets decoded.

use crate::SAMPLE_RATE;
use std::ops::Range;
use std::path::Path;
use transcribe_cpp::{Backend, Error, Model, ModelOptions, VadOptions, VadSession, VadSessionOptions};

const SECOND: usize = SAMPLE_RATE as usize;
/// A chunk ends at its last pause once it holds this much audio…
pub(crate) const MIN_CHUNK: usize = 10 * SECOND;
/// …or anywhere once it is this long without one, inside a 30 s window.
pub(crate) const MAX_CHUNK: usize = 25 * SECOND;
/// The shortest gap between two stretches of speech that is a pause.
const MIN_PAUSE: usize = 4 * SECOND / 10;
/// Silence at the end this long is a pause too; the last [`TRAILING_KEEP`] of
/// it stays in the open chunk, for speech the VAD hasn't caught yet.
const TRAILING_PAUSE: usize = SECOND;
const TRAILING_KEEP: usize = SECOND / 2;
/// Audio kept either side of the speech when silence is trimmed off.
const PAD: usize = SECOND / 5;

/// Silero voice activity detector running through `transcribe_cpp::VadSession`.
pub(crate) struct Vad {
    session: VadSession,
}

impl Vad {
    pub(crate) fn new(model_path: &Path) -> Result<Self, Error> {
        let model = Model::load_with(model_path, &ModelOptions { backend: Backend::Cpu, ..Default::default() })?;
        // Silero runs a tiny graph per 32 ms window: more threads only add
        // overhead.
        let session = model.vad_session_with(&VadSessionOptions { n_threads: 1 })?;
        Ok(Self { session })
    }

    /// The stretches of speech in `audio` (16 kHz mono), in order, as
    /// sample ranges. Speech still going at the end runs to `audio.len()`.
    pub(crate) fn speech(&mut self, audio: &[f32]) -> Result<Vec<Range<usize>>, Error> {
        if audio.is_empty() {
            return Ok(Vec::new());
        }
        let options = VadOptions {
            // Breaths between words stay inside one stretch.
            min_silence_ms: 300,
            ..Default::default()
        };
        let result = self.session.run(audio, &options)?;
        Ok(result
            .segments
            .into_iter()
            .filter_map(|seg| {
                let start = usize::try_from(seg.start_sample.max(0)).ok()?.min(audio.len());
                let end = usize::try_from(seg.end_sample.max(0)).ok()?.min(audio.len());
                (start < end).then_some(start..end)
            })
            .collect())
    }
}

/// Where the open chunk (`len` samples, with `speech` in it) ends, or `None`
/// to keep it open: at its last pause past [`MIN_CHUNK`]; once it reaches
/// [`MAX_CHUNK`] without one, in its widest gap, else at its end.
pub(crate) fn cut(speech: &[Range<usize>], len: usize) -> Option<usize> {
    let gaps = speech.windows(2).map(|pair| (pair[0].end, pair[1].start)).filter(|(from, to)| to > from);
    let pauses = gaps.clone().filter(|(from, to)| to - from >= MIN_PAUSE).map(|(from, to)| (from + to) / 2);
    let silent_from = speech.last().map_or(0, |s| s.end);
    let trailing = (len.saturating_sub(silent_from) >= TRAILING_PAUSE).then(|| len - TRAILING_KEEP);
    if let Some(at) = pauses.chain(trailing).rfind(|&at| at >= MIN_CHUNK) {
        return Some(at);
    }
    if len < MAX_CHUNK {
        return None;
    }
    let widest = gaps.map(|(from, to)| (to - from, (from + to) / 2)).filter(|&(_, at)| at >= SECOND).max_by_key(|&(width, _)| width);
    Some(widest.map_or(len, |(_, at)| at))
}

/// The part of `audio[..end]` worth decoding: from just before its first
/// speech to just after its last; `None` if it holds none.
pub(crate) fn span(speech: &[Range<usize>], end: usize) -> Option<Range<usize>> {
    let first = speech.first().filter(|s| s.start < end)?;
    let last = speech.iter().rev().find(|s| s.start < end)?;
    Some(first.start.saturating_sub(PAD)..(last.end + PAD).min(end))
}

#[cfg(test)]
// One stretch of speech is a one-range slice.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    const S: usize = SECOND;

    #[test]
    fn keeps_a_short_chunk_open() {
        assert_eq!(cut(&[], 3 * S), None);
        assert_eq!(cut(&[0..2 * S, 3 * S..5 * S], 6 * S), None, "a pause, but before MIN_CHUNK");
        assert_eq!(cut(&[0..9 * S, 9 * S + S / 10..12 * S], 12 * S), None, "a breath isn't a pause");
    }

    #[test]
    fn cuts_at_the_last_pause_past_the_minimum() {
        let speech = [0..4 * S, 5 * S..11 * S, 12 * S..14 * S, 15 * S..18 * S];
        assert_eq!(cut(&speech, 18 * S), Some(15 * S - S / 2));
        // Speech still going at the end doesn't move the cut.
        assert_eq!(cut(&speech[..3], 14 * S), Some(12 * S - S / 2));
    }

    #[test]
    fn trailing_silence_is_a_pause_keeping_its_end_open() {
        assert_eq!(cut(&[0..11 * S], 12 * S), Some(12 * S - TRAILING_KEEP));
        assert_eq!(cut(&[0..11 * S], 11 * S + S / 2), None, "not silent long enough yet");
        // A long silence with nothing said is dropped too.
        assert_eq!(cut(&[], 11 * S), Some(11 * S - TRAILING_KEEP));
    }

    #[test]
    fn a_chunk_without_pauses_is_cut_at_the_maximum() {
        // Breaths only: the widest of them.
        let speech = [0..8 * S, 8 * S + S / 10..20 * S, 20 * S + S / 5..25 * S];
        assert_eq!(cut(&speech, 25 * S), Some(20 * S + S / 10));
        // One long stretch: all of it.
        assert_eq!(cut(&[0..26 * S], 26 * S), Some(26 * S));
        // A pause only before MIN_CHUNK still beats cutting mid-word.
        assert_eq!(cut(&[0..3 * S, 4 * S..25 * S], 25 * S), Some(3 * S + S / 2));
    }

    #[test]
    fn spans_the_speech_with_some_margin() {
        assert_eq!(span(&[], 5 * S), None);
        assert_eq!(span(&[2 * S..3 * S, 4 * S..5 * S], 10 * S), Some(2 * S - PAD..5 * S + PAD));
        assert_eq!(span(&[0..3 * S], 3 * S), Some(0..3 * S), "clamped to the audio");
        // Only the speech before `end` counts.
        assert_eq!(span(&[S..2 * S, 6 * S..7 * S], 4 * S), Some(S - PAD..2 * S + PAD));
        assert_eq!(span(&[6 * S..7 * S], 4 * S), None);
    }
}
