//! What changed inside a line: the tokens of a removed line compared with
//! the tokens of the added line it is paired with.

use std::ops::Range;

use imara_diff::{Algorithm, Interner, NoSliderHeuristic, Token};

/// When less than this share of two lines is left unmarked they are
/// different lines, not two versions of one, and marks would only add noise.
const EMPHASIS_MIN: f64 = 0.4;

/// Maximum byte length of either line for word-level Myers diffing; wider lines
/// (e.g. multi-KB TSV rows or minified files) are marked as a whole-line change
/// so Myers cannot stall the UI thread.
const MAX_EMPHASIS_BYTES: usize = 16 * 1024;

/// Maximum non-whitespace tokens on either side for word-level Myers diffing.
const MAX_EMPHASIS_TOKENS: usize = 2048;

/// What kind of change a pair of lines is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineChange {
    /// The two lines are the same text.
    Identical,
    /// Only whitespace differs. The ranges cover the whitespace that changed.
    WhitespaceOnly,
    /// Part of the line changed. The ranges cover those parts.
    Partial,
    /// The lines have too little in common: the whole line is the change and
    /// there are no ranges.
    Whole,
}

/// The parts of a removed line and of its added counterpart that changed.
///
/// Ranges are byte offsets into each line's own text (not into the file),
/// start and end on character boundaries, are in order and never touch:
/// changes separated only by whitespace are one range. A side can have no
/// ranges while the other has some, when text was only inserted or only
/// deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Emphasis {
    /// What kind of change this is.
    pub change: LineChange,
    /// The changed parts of the old line.
    pub old: Vec<Range<usize>>,
    /// The changed parts of the new line.
    pub new: Vec<Range<usize>>,
}

/// The class of a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    /// Letters, digits, `_` and every non-ASCII character that is not
    /// whitespace, so accents and joined emoji stay inside their word.
    Word,
    /// A run of whitespace.
    Space,
    /// One ASCII punctuation or control character.
    Punctuation,
}

fn kind_of(c: char) -> TokenKind {
    if c.is_whitespace() {
        TokenKind::Space
    } else if c.is_alphanumeric() || c == '_' || !c.is_ascii() {
        TokenKind::Word
    } else {
        TokenKind::Punctuation
    }
}

/// Split `line` into tokens: words, whitespace runs and single punctuation
/// characters, with their byte ranges.
pub(crate) fn tokens(line: &str) -> impl Iterator<Item = (TokenKind, Range<usize>)> + '_ {
    let mut chars = line.char_indices().peekable();
    std::iter::from_fn(move || {
        let (start, first) = chars.next()?;
        let kind = kind_of(first);
        let mut end = start + first.len_utf8();
        if kind != TokenKind::Punctuation {
            while let Some(&(at, c)) = chars.peek() {
                if kind_of(c) != kind {
                    break;
                }
                end = at + c.len_utf8();
                chars.next();
            }
        }
        Some((kind, start..end))
    })
}

/// Whether two lines are the same once all whitespace is removed.
pub(crate) fn same_ignoring_whitespace(a: &str, b: &str) -> bool {
    a.chars().filter(|c| !c.is_whitespace()).eq(b.chars().filter(|c| !c.is_whitespace()))
}

/// Compare a removed line with the added line that replaced it.
///
/// The lines are split into words, whitespace and punctuation, and the words
/// and punctuation are aligned. Whitespace is looked at only when nothing
/// else changed, so re-indenting a line that also changed marks the change
/// and not the indentation. When one word was replaced by one word that
/// shares its start or end (`getStyle` to `getStyleObject`, `i32` to `i64`,
/// `colour` to `color`), only the part of the word that differs is marked.
pub fn emphasize(old: &str, new: &str) -> Emphasis {
    if old == new {
        return Emphasis { change: LineChange::Identical, old: Vec::new(), new: Vec::new() };
    }
    if old.len() > MAX_EMPHASIS_BYTES || new.len() > MAX_EMPHASIS_BYTES {
        let change = if same_ignoring_whitespace(old, new) { LineChange::WhitespaceOnly } else { LineChange::Whole };
        return Emphasis { change, old: Vec::new(), new: Vec::new() };
    }
    let old_tokens: Vec<Range<usize>> = solid(old);
    let new_tokens: Vec<Range<usize>> = solid(new);
    let same_tokens =
        old_tokens.len() == new_tokens.len() && old_tokens.iter().zip(&new_tokens).all(|(a, b)| old[a.clone()] == new[b.clone()]);
    if same_tokens {
        let (old_ranges, new_ranges) = whitespace_changes(old, &old_tokens, new, &new_tokens);
        return Emphasis { change: LineChange::WhitespaceOnly, old: old_ranges, new: new_ranges };
    }
    if old_tokens.len() > MAX_EMPHASIS_TOKENS || new_tokens.len() > MAX_EMPHASIS_TOKENS {
        return Emphasis { change: LineChange::Whole, old: Vec::new(), new: Vec::new() };
    }

    let mut interner = Interner::new(old_tokens.len() + new_tokens.len());
    let before: Vec<Token> = old_tokens.iter().map(|range| interner.intern(&old[range.clone()])).collect();
    let after: Vec<Token> = new_tokens.iter().map(|range| interner.intern(&new[range.clone()])).collect();
    let mut diff = imara_diff::Diff::default();
    diff.compute_with(Algorithm::Myers, &before, &after, interner.num_tokens());
    diff.postprocess_with(&before, &after, NoSliderHeuristic);

    // How much of the two lines is marked, in characters of words and
    // punctuation, decides whether marking is worth it at all.
    let characters = |line: &str, range: Range<usize>| line[range].chars().count();
    let total = |line: &str, tokens: &[Range<usize>]| tokens.iter().map(|token| characters(line, token.clone())).sum::<usize>();
    let all = total(old, &old_tokens) + total(new, &new_tokens);
    let mut marked = 0;
    let (mut old_ranges, mut new_ranges) = (Vec::new(), Vec::new());
    for hunk in diff.hunks() {
        let before = &old_tokens[hunk.before.start as usize..hunk.before.end as usize];
        let after = &new_tokens[hunk.after.start as usize..hunk.after.end as usize];
        if let ([a], [b]) = (before, after)
            && is_word(&old[a.clone()])
            && is_word(&new[b.clone()])
        {
            let (inner_old, inner_new) = refine(&old[a.clone()], &new[b.clone()]);
            let (inner_old, inner_new) =
                (a.start + inner_old.start..a.start + inner_old.end, b.start + inner_new.start..b.start + inner_new.end);
            marked += characters(old, inner_old.clone()) + characters(new, inner_new.clone());
            push(&mut old_ranges, old, inner_old);
            push(&mut new_ranges, new, inner_new);
            continue;
        }
        marked += total(old, before) + total(new, after);
        if let (Some(first), Some(last)) = (before.first(), before.last()) {
            push(&mut old_ranges, old, first.start..last.end);
        }
        if let (Some(first), Some(last)) = (after.first(), after.last()) {
            push(&mut new_ranges, new, first.start..last.end);
        }
    }
    if ((all - marked) as f64) < EMPHASIS_MIN * all as f64 {
        return Emphasis { change: LineChange::Whole, old: Vec::new(), new: Vec::new() };
    }
    Emphasis { change: LineChange::Partial, old: old_ranges, new: new_ranges }
}

/// The byte ranges of the words and punctuation of `line`.
fn solid(line: &str) -> Vec<Range<usize>> {
    tokens(line).filter(|(kind, _)| *kind != TokenKind::Space).map(|(_, range)| range).collect()
}

fn is_word(token: &str) -> bool {
    token.chars().next().is_some_and(|c| kind_of(c) == TokenKind::Word)
}

/// Add `range` to `ranges`, joining it to the last one when only whitespace
/// lies between them. Empty ranges are dropped.
fn push(ranges: &mut Vec<Range<usize>>, line: &str, range: Range<usize>) {
    if range.is_empty() {
        return;
    }
    if let Some(last) = ranges.last_mut()
        && line[last.end..range.start].chars().all(char::is_whitespace)
    {
        last.end = range.end;
        return;
    }
    ranges.push(range);
}

/// The whitespace that differs between two lines whose words and punctuation
/// are the same: the gaps before, between and after the tokens, compared one
/// by one.
fn whitespace_changes(
    old: &str,
    old_tokens: &[Range<usize>],
    new: &str,
    new_tokens: &[Range<usize>],
) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let gap = |line: &str, tokens: &[Range<usize>], at: usize| {
        let start = if at == 0 { 0 } else { tokens[at - 1].end };
        let end = tokens.get(at).map_or(line.len(), |token| token.start);
        start..end
    };
    let (mut old_ranges, mut new_ranges) = (Vec::new(), Vec::new());
    for at in 0..=old_tokens.len() {
        let (a, b) = (gap(old, old_tokens, at), gap(new, new_tokens, at));
        if old[a.clone()] != new[b.clone()] {
            if !a.is_empty() {
                old_ranges.push(a);
            }
            if !b.is_empty() {
                new_ranges.push(b);
            }
        }
    }
    (old_ranges, new_ranges)
}

/// The parts of two different words that differ, as ranges inside each word.
///
/// The words are split into their pieces (`getTokenStyle` is `get`, `Token`,
/// `Style`; `debounce_ms` is `debounce`, `_`, `ms`; `i32` is `i`, `32`) and
/// the pieces both words start and end with are left unmarked. When that
/// leaves one piece on each side and they share at least half their
/// characters at the two ends, only the characters between are marked.
/// Otherwise the result is whole pieces, or the whole words when no piece is
/// shared.
fn refine(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let (old_pieces, new_pieces) = (pieces(old), pieces(new));
    let shorter = old_pieces.len().min(new_pieces.len());
    let head = old_pieces.iter().zip(&new_pieces).take_while(|(a, b)| old[(*a).clone()] == new[(*b).clone()]).count();
    let tail = old_pieces
        .iter()
        .rev()
        .zip(new_pieces.iter().rev())
        .take(shorter - head)
        .take_while(|(a, b)| old[(*a).clone()] == new[(*b).clone()])
        .count();
    let middle = |word: &str, pieces: &[Range<usize>]| {
        let start = pieces.get(head).map_or(word.len(), |piece| piece.start);
        let end = if tail == 0 { word.len() } else { pieces[pieces.len() - tail].start };
        start..end.max(start)
    };
    let (old_middle, new_middle) = (middle(old, &old_pieces), middle(new, &new_pieces));
    if old_pieces.len() - head - tail != 1 || new_pieces.len() - head - tail != 1 {
        return (old_middle, new_middle);
    }

    // One piece against one piece: look at their characters.
    let (a, b) = (&old[old_middle.clone()], &new[new_middle.clone()]);
    let (a_chars, b_chars) = (a.chars().count(), b.chars().count());
    let shorter = a_chars.min(b_chars);
    let head_chars = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let tail_chars = a.chars().rev().zip(b.chars().rev()).take(shorter - head_chars).take_while(|(x, y)| x == y).count();
    let shared = head_chars + tail_chars;
    if shared < 3 || shared * 2 < a_chars.max(b_chars) {
        return (old_middle, new_middle);
    }
    let inner = |piece: &str, offset: usize, count: usize| {
        let at = |nth: usize| piece.char_indices().nth(nth).map_or(piece.len(), |(at, _)| at);
        offset + at(head_chars)..offset + at(count - tail_chars)
    };
    (inner(a, old_middle.start, a_chars), inner(b, new_middle.start, b_chars))
}

/// Split a word where a reader sees its parts: at `_`, between a lower-case
/// letter and an upper-case one, before the last capital of an acronym that
/// runs into a word (`HTML` + `Parser`), and between letters and digits.
fn pieces(word: &str) -> Vec<Range<usize>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Lower,
        Upper,
        Digit,
        Underscore,
        Other,
    }
    let class = |c: char| {
        if c == '_' {
            Class::Underscore
        } else if c.is_numeric() {
            Class::Digit
        } else if c.is_uppercase() {
            Class::Upper
        } else if c.is_lowercase() {
            Class::Lower
        } else {
            Class::Other
        }
    };
    let chars: Vec<(usize, Class)> = word.char_indices().map(|(at, c)| (at, class(c))).collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    for at in 1..chars.len() {
        let (previous, current) = (chars[at - 1].1, chars[at].1);
        let next = chars.get(at + 1).map(|&(_, class)| class);
        let boundary = match (previous, current) {
            (Class::Upper, Class::Lower) => false,
            (Class::Upper, Class::Upper) => next == Some(Class::Lower),
            (a, b) => a != b,
        };
        if boundary {
            pieces.push(start..chars[at].0);
            start = chars[at].0;
        }
    }
    if !word.is_empty() {
        pieces.push(start..word.len());
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// The emphasised text of each side, for readable assertions.
    fn marked<'a>(old: &'a str, new: &'a str) -> (LineChange, Vec<&'a str>, Vec<&'a str>) {
        let emphasis = emphasize(old, new);
        for (line, ranges) in [(old, &emphasis.old), (new, &emphasis.new)] {
            for pair in ranges.windows(2) {
                assert!(pair[0].end < pair[1].start, "ranges touch or overlap: {ranges:?}");
            }
            for range in ranges {
                assert!(!range.is_empty() && line.is_char_boundary(range.start) && line.is_char_boundary(range.end));
            }
        }
        let text = |line: &'a str, ranges: &[Range<usize>]| ranges.iter().map(|range| &line[range.clone()]).collect();
        (emphasis.change, text(old, &emphasis.old), text(new, &emphasis.new))
    }

    #[test]
    fn tokens_are_words_spaces_and_single_punctuation() {
        let line = "a_b1  += \"é\";";
        let split: Vec<&str> = tokens(line).map(|(_, range)| &line[range]).collect();
        assert_eq!(split, ["a_b1", "  ", "+", "=", " ", "\"", "é", "\"", ";"]);
    }

    #[test]
    fn only_the_inserted_expression_is_marked() {
        let (change, old, new) =
            marked("const style = getTokenStyleObject(token);", "const style = token.htmlStyle ?? getTokenStyleObject(token);");
        assert_eq!(change, LineChange::Partial);
        assert_eq!(old, Vec::<&str>::new());
        assert_eq!(new, ["token.htmlStyle ??"]);
    }

    #[test]
    fn the_same_holds_inside_indented_lines() {
        let (_, old, new) =
            marked("    const style = getTokenStyleObject(token);", "        const style = token.htmlStyle ?? getTokenStyleObject(token);");
        assert_eq!((old, new), (vec![], vec!["token.htmlStyle ??"]));
    }

    #[test]
    fn separate_changes_stay_separate_and_neighbours_merge() {
        let (_, old, new) = marked("let total = add(first, second);", "let sum = add(first, third);");
        assert_eq!((old, new), (vec!["total", "second"], vec!["sum", "third"]));

        // Two changed words with only a space between them are one range.
        let (_, old, new) = marked("return alpha beta;", "return gamma delta;");
        assert_eq!((old, new), (vec!["alpha beta"], vec!["gamma delta"]));
    }

    #[test]
    fn a_changed_word_is_refined_to_the_piece_that_differs() {
        assert_eq!(marked("let n: i32 = 0;", "let n: i64 = 0;"), (LineChange::Partial, vec!["32"], vec!["64"]));
        assert_eq!(marked("call(getStyle);", "call(getStyleObject);"), (LineChange::Partial, vec![], vec!["Object"]));
        assert_eq!(marked("pub debounce: u64,", "pub debounce_ms: u64,"), (LineChange::Partial, vec![], vec!["_ms"]));
        assert_eq!(marked("pub debounce_ms: u64,", "pub debounce_millis: u64,"), (LineChange::Partial, vec!["ms"], vec!["millis"]));
        assert_eq!(marked("the colour is set", "the color is set"), (LineChange::Partial, vec!["u"], vec![]));
        assert_eq!(marked("use HTMLParser;", "use XMLParser;"), (LineChange::Partial, vec!["HTML"], vec!["XML"]));
        // Nothing shared: the whole word.
        assert_eq!(marked("let width = 1;", "let height = 1;"), (LineChange::Partial, vec!["width"], vec!["height"]));
    }

    #[test]
    fn whitespace_only_changes_are_flagged_and_point_at_the_whitespace() {
        let (change, old, new) = marked("    foo(a,b);", "\tfoo(a, b);");
        assert_eq!(change, LineChange::WhitespaceOnly);
        assert_eq!((old, new), (vec!["    "], vec!["\t", " "]));

        let (change, old, new) = marked("x = 1", "x = 1   ");
        assert_eq!((change, old, new), (LineChange::WhitespaceOnly, vec![], vec!["   "]));
    }

    #[test]
    fn unrelated_lines_get_no_ranges() {
        let emphasis = emphasize("fn main() {", "let answer = compute(input)?;");
        assert_eq!(emphasis, Emphasis { change: LineChange::Whole, old: vec![], new: vec![] });
        assert_eq!(emphasize("same", "same").change, LineChange::Identical);
    }

    #[test]
    fn non_ascii_text_is_cut_on_character_boundaries() {
        assert_eq!(marked("let s = \"héllo wörld\";", "let s = \"héllo wörlds\";"), (LineChange::Partial, vec![], vec!["s"]));
        assert_eq!(marked("名前 = 太郎;", "名前 = 花子;"), (LineChange::Partial, vec!["太郎"], vec!["花子"]));
        assert_eq!(marked("say(\"🙂\", x);", "say(\"🙃\", x);"), (LineChange::Partial, vec!["🙂"], vec!["🙃"]));
        // An accent typed as a combining mark stays inside its word.
        let (_, old, new) = marked("cafe\u{301} = 1", "cafe = 1");
        assert_eq!((old, new), (vec!["\u{301}"], vec![]));
    }

    #[test]
    fn words_split_into_readable_pieces() {
        let split = |word: &'static str| -> Vec<&'static str> { pieces(word).into_iter().map(|range| &word[range]).collect() };
        assert_eq!(split("getTokenStyle"), ["get", "Token", "Style"]);
        assert_eq!(split("debounce_ms"), ["debounce", "_", "ms"]);
        assert_eq!(split("HTMLParser2"), ["HTML", "Parser", "2"]);
        assert_eq!(split("x"), ["x"]);
        assert_eq!(split("MAX_LEN"), ["MAX", "_", "LEN"]);
    }
}
