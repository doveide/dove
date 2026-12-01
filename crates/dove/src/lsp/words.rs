//! Word-based completion (VS Code's `wordBasedSuggestions`): the words of
//! the open documents, for files without a server or when the server has
//! nothing to offer.

use std::collections::{HashMap, HashSet};

use dove_lsp::lsp_types as lsp;
use gpui_kit::component::input::Rope;

/// The text read for one request, across the documents: enough for a big
/// file around the caret, small enough that typing stays instant.
pub(super) const BUDGET: usize = 200_000;

/// The most words offered (VS Code stops at 10 000 as well).
pub(super) const MAX_WORDS: usize = 10_000;

/// The words of `current` (nearest to byte `offset` first), then those of
/// `others` in order, each once. The word being typed at the caret is left
/// out, as are words shorter than two characters and numbers. At most
/// [`BUDGET`] bytes are read: a window around the caret, then the start of
/// each other document while the budget lasts.
pub(super) fn collect(current: &Rope, offset: usize, others: &[Rope]) -> Vec<String> {
    let offset = current.floor_char_boundary(offset.min(current.len()));
    // A window of the budget around the caret, wider on one side when the
    // other runs out.
    let end = (offset.saturating_sub(BUDGET / 2) + BUDGET).min(current.len());
    let start = current.floor_char_boundary(end.saturating_sub(BUDGET));
    let end = current.floor_char_boundary(end);
    let text = current.slice(start..end).to_string();
    let caret = offset - start;

    let mut typed = None;
    let mut nearest: HashMap<&str, usize> = HashMap::new();
    for (at, word) in words(&text) {
        let word_end = at + word.len();
        if at <= caret && caret <= word_end {
            typed = Some(word);
            continue;
        }
        let distance = if word_end < caret { caret - word_end } else { at - caret };
        nearest
            .entry(word)
            .and_modify(|best| *best = (*best).min(distance))
            .or_insert(distance);
    }
    if let Some(typed) = typed {
        nearest.remove(typed);
    }
    let mut ranked: Vec<(&str, usize)> = nearest.into_iter().collect();
    ranked.sort_unstable_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(b.0)));
    ranked.truncate(MAX_WORDS);

    let mut seen: HashSet<String> = ranked.iter().map(|(word, _)| (*word).to_owned()).collect();
    let mut out: Vec<String> = ranked.into_iter().map(|(word, _)| word.to_owned()).collect();
    let mut left = BUDGET.saturating_sub(end - start);
    for other in others {
        if left == 0 || out.len() >= MAX_WORDS {
            break;
        }
        let end = other.floor_char_boundary(left.min(other.len()));
        left -= end;
        let text = other.slice(..end).to_string();
        for (_, word) in words(&text) {
            if Some(word) == typed || seen.contains(word) {
                continue;
            }
            seen.insert(word.to_owned());
            out.push(word.to_owned());
            if out.len() >= MAX_WORDS {
                break;
            }
        }
    }
    out
}

/// `words` as completion items, ranked in their order after any server's.
pub(super) fn items(words: Vec<String>) -> Vec<lsp::CompletionItem> {
    words
        .into_iter()
        .enumerate()
        .map(|(ix, word)| lsp::CompletionItem {
            label: word,
            kind: Some(lsp::CompletionItemKind::TEXT),
            // `~` sorts after letters and digits, which servers' sort texts use.
            sort_text: Some(format!("~{ix:05}")),
            ..Default::default()
        })
        .collect()
}

/// Every identifier-like word in `text` (letters, digits and `_`) with its
/// byte offset, skipping one-character words and numbers.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (start, first) = rest.find(|(_, c)| is_word(*c))?;
            let mut end = start + first.len_utf8();
            let mut chars = 1;
            while let Some(&(at, c)) = rest.peek()
                && is_word(c)
            {
                end = at + c.len_utf8();
                chars += 1;
                rest.next();
            }
            if chars >= 2 && !first.is_ascii_digit() {
                return Some((start, &text[start..end]));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn rope(text: &str) -> Rope {
        Rope::from(text)
    }

    #[test]
    fn nearest_first_without_the_typed_word() {
        let text = "alpha beta gamma\nlet value = be + delta;\nomega alpha";
        let caret = text.find("be +").unwrap() + 2;
        let words = collect(&rope(text), caret, &[]);
        assert_eq!(words, ["delta", "value", "omega", "let", "gamma", "alpha", "beta"]);
    }

    #[test]
    fn skips_short_words_and_numbers_and_keeps_unicode() {
        let words = collect(&rope("a 42 x1 _y 3px größe naïve_name "), 0, &[]);
        assert_eq!(words, ["x1", "_y", "größe", "naïve_name"]);
    }

    #[test]
    fn other_documents_follow_once_each() {
        let others = [rope("shared other_one"), rope("other_two shared current")];
        let words = collect(&rope("current shared cur"), 18, &others);
        assert_eq!(words, ["shared", "current", "other_one", "other_two"]);
    }

    #[test]
    fn reads_at_most_the_budget() {
        // The window around the caret takes the whole budget: the far end of
        // this document and the other documents are not read.
        let near = "near ".repeat(BUDGET / 5);
        let text = format!(" {near}far_away");
        let words = collect(&rope(&text), 0, &[rope("elsewhere")]);
        assert_eq!(words, ["near"]);

        // A small document leaves the rest of the budget to the others.
        let big = format!("{} tail_word", "head ".repeat(BUDGET / 5));
        let words = collect(&rope("mine"), 0, &[rope(&big)]);
        assert_eq!(words, ["head"]);
    }

    #[test]
    fn caps_the_word_count() {
        let text: String = (0..MAX_WORDS + 50).map(|ix| format!("w{ix} ")).collect();
        assert_eq!(collect(&rope(&text), text.len(), &[]).len(), MAX_WORDS);
    }

    #[test]
    fn items_rank_in_order() {
        let items = items(vec!["zeta".into(), "alpha".into()]);
        assert_eq!(items[0].label, "zeta");
        assert_eq!(items[0].kind, Some(lsp::CompletionItemKind::TEXT));
        assert!(items[0].sort_text < items[1].sort_text);
    }
}
