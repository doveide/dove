//! The thinking-loop guard.
//!
//! Models sometimes fall into a degenerate loop: they emit the same paragraph
//! again and again (byte-identical, or with cosmetic wording drift) until the
//! output cap. DeepSeek V4 can write hundreds of thousands of such tokens in
//! one reply. [`LoopDetector`] watches the streamed reasoning and answer text
//! and recognizes three shapes:
//! 1. exact suffix cycles (every model the guard covers);
//! 2. near-duplicate paragraphs (word-trigram Jaccard over recent paragraphs);
//! 3. a progress-lexicon stall: paragraphs that recycle recent wording and name
//!    nothing new.
//!
//! 2 and 3 run only at [`LoopGuardLevel::Semantic`] (DeepSeek, Gemini, Grok,
//! the `thinking-loop-guard` catalog axis); Claude is not guarded. On a hit
//! the turn ends with a retryable error and no content: degenerate output is
//! replay garbage. `DOVE_NO_THINKING_LOOP_GUARD=1` turns the guard off.

use std::{collections::HashSet, sync::LazyLock};

use regex::Regex;

use crate::types::Model;

/// Lead phrase of the error a tripped guard ends the turn with.
pub const LOOP_MARKER: &str = "Thinking loop detected";
/// Lead phrase of the error a server-declared repetition stop ends the turn with.
pub const REPETITION_STOP_MARKER: &str = "Provider reported a repetition stop";

/// Whether `error` (a `Done` message's) is a loop the guard or the server cut short.
pub fn is_loop_error(error: &str) -> bool {
    error.starts_with(LOOP_MARKER) || error.starts_with(REPETITION_STOP_MARKER)
}

const EXACT_TAIL_WINDOW: usize = 4096;
const EXACT_MAX_UNIT: usize = 1024;
const EXACT_CHECK_STRIDE: usize = 128;
const EXACT_SHORT_MAX_UNIT: usize = 60;
const EXACT_SHORT_MIN_REPEATED_CHARS: usize = 180;
const EXACT_LONG_MIN_REPEATED_CHARS: usize = 1024;
const EXACT_PUNCTUATION_MIN_REPEATED_CHARS: usize = EXACT_LONG_MIN_REPEATED_CHARS;
const SEGMENT_CHAR_CAP: usize = 700;
const SEGMENT_MIN_NORM_CHARS: usize = 60;
const SEGMENT_WINDOW: usize = 16;
const SEGMENT_SIMILARITY: f64 = 0.8;
const SEGMENT_MIN_COUNT: usize = 8;
const SEGMENT_MIN_CLUSTER: usize = 4;
const LEX_NOVELTY_WINDOW: usize = 8;
const LEX_STALL_NOVELTY_FLOOR: f64 = 0.2;
const LEX_STALL_MIN_RUN: usize = 8;

static SEGMENT_BOUNDARY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n").expect("boundary pattern"));
/// A concrete reference: a code span, a file extension or dotted member, a
/// multi-segment path, a snake/camel/Pascal identifier.
static CONCRETE_ANCHOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`[^`]+`|\b\w{2,}\.[a-zA-Z]\w{0,4}\b|[\w-]+(?:/[\w-]+){2,}|\b\w+_\w+\b|\b[a-z]+[A-Z]\w*\b|\b[A-Z][a-z]+[A-Z]\w*\b")
        .expect("anchor pattern")
});

/// How much of the guard runs on a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopGuardLevel {
    Off,
    /// Exact suffix cycles only.
    Exact,
    /// Exact cycles plus the paragraph heuristics.
    Semantic,
}

/// The level for `model` (the `thinking-loop-guard` axis: `off` for
/// Anthropic, `semantic` for DeepSeek, Gemini and xAI, `exact` otherwise).
pub fn loop_guard_level(model: &Model) -> LoopGuardLevel {
    if std::env::var("DOVE_NO_THINKING_LOOP_GUARD").as_deref() == Ok("1") {
        return LoopGuardLevel::Off;
    }
    let id = model.id.to_lowercase();
    if id.contains("claude") {
        LoopGuardLevel::Off
    } else if ["deepseek", "gemini", "grok"].iter().any(|family| id.contains(family)) {
        LoopGuardLevel::Semantic
    } else {
        LoopGuardLevel::Exact
    }
}

/// Fed the deltas of one channel (reasoning, or answer text). `push` returns
/// why the first time a loop shape is recognized.
pub(crate) struct LoopDetector {
    semantic: bool,
    tail: Vec<char>,
    since_scan: usize,
    pending: String,
    window: Vec<HashSet<String>>,
    count: usize,
    word_window: Vec<HashSet<String>>,
    lex_stall_run: usize,
    anchor_window: Vec<HashSet<String>>,
}

impl LoopDetector {
    pub fn new(semantic: bool) -> Self {
        Self {
            semantic,
            tail: Vec::new(),
            since_scan: 0,
            pending: String::new(),
            window: Vec::new(),
            count: 0,
            word_window: Vec::new(),
            lex_stall_run: 0,
            anchor_window: Vec::new(),
        }
    }

    pub fn push(&mut self, delta: &str) -> Option<String> {
        if delta.is_empty() {
            return None;
        }
        let added = delta.chars().count();
        self.tail.extend(delta.chars());
        if self.tail.len() > EXACT_TAIL_WINDOW {
            self.tail.drain(..self.tail.len() - EXACT_TAIL_WINDOW);
        }
        self.since_scan += added;
        if self.since_scan >= EXACT_CHECK_STRIDE || added >= EXACT_CHECK_STRIDE {
            self.since_scan = 0;
            if let Some(hit) = self.exact() {
                return Some(hit);
            }
        }
        if !self.semantic {
            return None;
        }
        self.pending.push_str(delta);
        loop {
            let raw = if let Some(boundary) = SEGMENT_BOUNDARY.find(&self.pending) {
                let raw = self.pending[..boundary.start()].to_owned();
                self.pending.drain(..boundary.end());
                raw
            } else if let Some((cut, _)) = self.pending.char_indices().nth(SEGMENT_CHAR_CAP) {
                // A runaway paragraph without a blank line still segments.
                let raw = self.pending[..cut].to_owned();
                self.pending.drain(..cut);
                raw
            } else {
                return None;
            };
            if let Some(hit) = self.consume_chunks(&raw) {
                return Some(hit);
            }
        }
    }

    /// The last check when the channel ends: the trailing paragraph, and an
    /// exact scan the stride may have skipped.
    pub fn flush(&mut self) -> Option<String> {
        if let Some(hit) = self.exact() {
            return Some(hit);
        }
        if !self.semantic || self.pending.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut self.pending);
        self.consume_chunks(&rest)
    }

    fn exact(&self) -> Option<String> {
        detect_exact_suffix_cycle(&self.tail).map(|(len, times)| format!("repeated an exact {len}-character cycle {times}× back-to-back"))
    }

    fn consume_chunks(&mut self, raw: &str) -> Option<String> {
        let mut rest = raw;
        while !rest.is_empty() {
            let cut = rest.char_indices().nth(SEGMENT_CHAR_CAP).map_or(rest.len(), |(at, _)| at);
            let (chunk, tail) = rest.split_at(cut);
            rest = tail;
            if let Some(hit) = self.consume_segment(chunk) {
                return Some(hit);
            }
        }
        None
    }

    fn consume_segment(&mut self, raw: &str) -> Option<String> {
        // Summary titles and code lines are formatting, not reasoning.
        let segment: Vec<&str> = raw.split('\n').filter(|line| !is_code_line(line) && !is_title_line(line)).collect();
        let segment = segment.join("\n");
        let normalized = normalize_segment(&segment);
        if normalized.len() < SEGMENT_MIN_NORM_CHARS {
            return None;
        }

        let fingerprint = trigram_shingles(&normalized);
        let cluster = 1 + self.window.iter().filter(|prev| jaccard(&fingerprint, prev) >= SEGMENT_SIMILARITY).count();

        let words: HashSet<String> = normalized.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect();
        let prior: HashSet<&String> = self.word_window.iter().flatten().collect();
        let unseen = words.iter().filter(|word| !prior.contains(word)).count();
        let novelty = if prior.is_empty() { 1.0 } else { unseen as f64 / words.len() as f64 };

        let anchors: HashSet<String> =
            CONCRETE_ANCHOR.find_iter(&segment).map(|m| m.as_str().replace('`', "").to_lowercase()).collect();
        let new_anchor = anchors.iter().any(|anchor| self.anchor_window.iter().all(|seen| !seen.contains(anchor)));

        if novelty <= LEX_STALL_NOVELTY_FLOOR && !new_anchor {
            self.lex_stall_run += 1;
        } else {
            self.lex_stall_run = 0;
        }

        push_bounded(&mut self.window, fingerprint, SEGMENT_WINDOW);
        push_bounded(&mut self.word_window, words, LEX_NOVELTY_WINDOW);
        push_bounded(&mut self.anchor_window, anchors, LEX_NOVELTY_WINDOW);
        self.count += 1;

        if self.count >= SEGMENT_MIN_COUNT {
            if cluster >= SEGMENT_MIN_CLUSTER {
                return Some(format!("{cluster} near-identical segments within the last {SEGMENT_WINDOW}"));
            }
            if self.lex_stall_run >= LEX_STALL_MIN_RUN {
                return Some(format!("{} low-information segments recycling recent wording", self.lex_stall_run));
            }
        }
        None
    }
}

fn push_bounded<T>(window: &mut Vec<T>, item: T, max: usize) {
    window.push(item);
    if window.len() > max {
        window.remove(0);
    }
}

/// A fence, an indented line that is not a nested list item, or a line
/// ending in a block, statement or markup delimiter.
fn is_code_line(line: &str) -> bool {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.starts_with("```") {
        return true;
    }
    if (line.starts_with("  ") || line.starts_with('\t')) && !is_list_item(trimmed) {
        return true;
    }
    line.trim_end_matches([' ', '\t']).ends_with(['{', '}', '[', ']', '(', ';', ',', '>'])
}

fn is_list_item(text: &str) -> bool {
    let rest = if let Some(rest) = text.strip_prefix(['-', '*', '+']) {
        rest
    } else {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        match text[digits..].strip_prefix(['.', ')']) {
            Some(rest) if digits > 0 => rest,
            _ => return false,
        }
    };
    rest.starts_with([' ', '\t'])
}

/// `## Heading` or a whole-line `**Title**`.
fn is_title_line(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with([' ', '\t']) {
        return true;
    }
    let trimmed = trimmed.trim_end_matches([' ', '\t']);
    trimmed.len() > 4 && trimmed.starts_with("**") && trimmed.ends_with("**")
}

/// Lowercase words, dropping pure numbers and punctuation.
fn normalize_segment(segment: &str) -> String {
    let lowered: String =
        segment.to_lowercase().chars().map(|ch| if ch.is_ascii_lowercase() || ch.is_ascii_digit() { ch } else { ' ' }).collect();
    lowered.split_whitespace().filter(|token| token.bytes().any(|b| b.is_ascii_lowercase())).collect::<Vec<_>>().join(" ")
}

fn trigram_shingles(normalized: &str) -> HashSet<String> {
    let words: Vec<&str> = normalized.split(' ').filter(|w| !w.is_empty()).collect();
    if words.len() < 3 {
        return if words.is_empty() { HashSet::new() } else { HashSet::from([words.join(" ")]) };
    }
    words.windows(3).map(|w| w.join(" ")).collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let intersection = a.intersection(b).count();
    let union = a.len() + b.len() - intersection;
    if union == 0 { 0.0 } else { intersection as f64 / union as f64 }
}

/// An exact cycle at the end of `text`: (unit length, repeats). A Z-array
/// over the reversed tail finds every suffix period in linear time. Short
/// units need four repeats over 180 characters; long ones (or short ones
/// spanning a line break) three repeats over 1024. A unit without a letter
/// or pictograph counts only past 1024 characters, and never when it holds
/// only digits and whitespace (padding, zero-filled dumps).
fn detect_exact_suffix_cycle(text: &[char]) -> Option<(usize, usize)> {
    let n = text.len();
    if n < EXACT_SHORT_MIN_REPEATED_CHARS {
        return None;
    }
    let last = n - 1;
    let max_unit = EXACT_MAX_UNIT.min(n / 3);
    let mut z = vec![0usize; max_unit + 1];
    let (mut left, mut right) = (0usize, 0usize);
    for i in 1..=max_unit {
        let mut zi = if i <= right { (right - i + 1).min(z[i - left]) } else { 0 };
        while i + zi < n && text[last - zi] == text[last - i - zi] {
            zi += 1;
        }
        z[i] = zi;
        if i + zi > right + 1 {
            left = i;
            right = i + zi - 1;
        }
    }
    for len in 2..=max_unit {
        let count = 1 + z[len] / len;
        let min_count = if len <= EXACT_SHORT_MAX_UNIT { 4 } else { 3 };
        if count < min_count {
            continue;
        }
        let unit = &text[n - len..];
        if unit.iter().any(|&ch| ch.is_alphabetic() || is_pictographic(ch)) {
            let min_chars = if len <= EXACT_SHORT_MAX_UNIT && !unit.contains(&'\n') {
                EXACT_SHORT_MIN_REPEATED_CHARS
            } else {
                EXACT_LONG_MIN_REPEATED_CHARS
            };
            if len * count >= min_chars {
                return Some((len, count));
            }
            continue;
        }
        if unit.iter().all(|&ch| ch.is_numeric() || ch.is_whitespace()) {
            continue;
        }
        if len * count >= EXACT_PUNCTUATION_MIN_REPEATED_CHARS {
            return Some((len, count));
        }
    }
    None
}

fn is_pictographic(ch: char) -> bool {
    matches!(ch as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(detector: &mut LoopDetector, text: &str, piece: usize) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(piece) {
            if let Some(hit) = detector.push(&chunk.iter().collect::<String>()) {
                return Some(hit);
            }
        }
        detector.flush()
    }

    #[test]
    fn exact_cycles_trip_and_ordinary_text_does_not() {
        let unit = "I should read the config file again to be sure. ";
        let mut detector = LoopDetector::new(false);
        let hit = feed(&mut detector, &unit.repeat(8), 7).expect("an exact cycle");
        assert!(hit.contains(&format!("{}-character cycle", unit.chars().count())), "{hit}");

        // Numbered steps (no exact cycle), padding and a long divider are not loops.
        let steps: String = (0..200).map(|n| format!("Step {n} touches file_{n}.rs and checks value {}. ", n * 7)).collect();
        assert_eq!(feed(&mut LoopDetector::new(false), &steps, 13), None);
        assert_eq!(feed(&mut LoopDetector::new(false), &"0".repeat(3000), 64), None);
        assert_eq!(feed(&mut LoopDetector::new(false), &"-".repeat(500), 64), None);
        // A punctuation-only runaway counts once it is long.
        assert!(feed(&mut LoopDetector::new(false), &"?!".repeat(700), 64).is_some());
    }

    #[test]
    fn near_duplicate_paragraphs_trip_the_semantic_guard_only() {
        // Each pass differs (its number), so the text has no exact cycle.
        let paragraph = |n: usize| {
            format!(
                "Attempt {n}: let me verify the approach once more before acting. The plan is to check the \
                 configuration, confirm the settings are right and then continue with the implementation as described."
            )
        };
        let text: String = (0..12).map(|n| format!("{}\n\n", paragraph(n))).collect();
        let hit = feed(&mut LoopDetector::new(true), &text, 9).expect("near-duplicate paragraphs");
        assert!(hit.contains("near-identical segments"), "{hit}");
        assert_eq!(feed(&mut LoopDetector::new(false), &text, 9), None, "exact level ignores drifting paragraphs");
    }

    #[test]
    fn distinct_reasoning_is_left_alone() {
        // Pseudo-words: every paragraph draws mostly new vocabulary.
        let word = |i: usize| -> String {
            let letters = b"abcdefghijklmnopqrstuvwxyz";
            [i % 26, (i / 26) % 26, (i / 676) % 26].iter().map(|&k| letters[k] as char).collect()
        };
        let text: String = (0..30)
            .map(|n| {
                let words: Vec<String> = (0..40).map(|k| word(n * 40 + k * 3 + 1000)).collect();
                format!("{}.\n\n", words.join(" "))
            })
            .collect();
        assert_eq!(feed(&mut LoopDetector::new(true), &text, 11), None);
    }

    #[test]
    fn levels_follow_the_model_family() {
        let mut model = crate::providers::test_support::model(crate::types::Api::OpenAiChat, "deepseek", "deepseek-v4-pro", "");
        assert_eq!(loop_guard_level(&model), LoopGuardLevel::Semantic);
        model.id = "claude-sonnet-5".into();
        assert_eq!(loop_guard_level(&model), LoopGuardLevel::Off);
        model.id = "gpt-5.5".into();
        assert_eq!(loop_guard_level(&model), LoopGuardLevel::Exact);
    }
}
