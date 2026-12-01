//! dove patch (completion): client-side filtering and ranking of completion
//! items, the way VS Code's suggest widget does it.
//!
//! The language server is asked once per word; every later keystroke in that
//! word filters and ranks the cached list here. Matching is fuzzy and
//! camelCase-aware: the query's characters must appear in order, the first one
//! on a word start (`c` matches `Console` and `WebContext` but not
//! `description`, like VS Code's default `matchOnWordStartOnly`).

use std::{collections::HashMap, ops::Range};

use lsp_types::CompletionItem;

/// Only the first characters of a long target take part in matching.
const MAX_TARGET_CHARS: usize = 256;
/// The match starts at the first character of the target.
const BONUS_START: i32 = 16;
/// The character follows a separator (`_`, `.`, `-`, ...) or is a camelCase hump.
const BONUS_WORD_START: i32 = 10;
/// The character directly follows the previous matched one. Worth a little
/// more than a word start, so a contiguous prefix beats scattered word starts
/// (`abc` prefers `abc_def` to `a_b_c`)...
const BONUS_CONSECUTIVE: i32 = 11;
/// The query character has the same case as the target character. ...but
/// less than a word start in the query's case, so `gEBI` takes the humps of
/// `getElementById` rather than its contiguous `ge`.
const BONUS_EXACT_CASE: i32 = 2;
/// Every matched character.
const SCORE_MATCH: i32 = 1;

/// How well a query matches a target, see [`fuzzy_match`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better. An empty query scores 0.
    pub score: i32,
    /// Byte ranges of the matched characters in the target, ordered, merged
    /// when adjacent.
    pub ranges: Vec<Range<usize>>,
}

/// Match `query` against `target` the way VS Code filters completions.
///
/// The query's characters must occur in `target` in order, compared
/// case-insensitively, and the first one must sit on a word start: the start
/// of the target, after a non-alphanumeric character, or on a camelCase hump.
/// Among all alignments the best scoring one wins: prefix and word-start hits,
/// consecutive runs and exact case score higher. Returns `None` when there is
/// no match. An empty query matches everything with score 0.
pub fn fuzzy_match(query: &str, target: &str) -> Option<FuzzyMatch> {
    let query: Vec<char> = query.chars().collect();
    if query.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            ranges: Vec::new(),
        });
    }
    let target: Vec<(usize, char)> = target.char_indices().take(MAX_TARGET_CHARS).collect();
    let (n, m) = (query.len(), target.len());
    if n > m {
        return None;
    }
    {
        // Cheap rejection: the characters must occur in order at all.
        let mut rest = target.iter();
        for &q in &query {
            if !rest.any(|&(_, t)| chars_eq_ignore_case(q, t)) {
                return None;
            }
        }
    }

    // `score[i * m + j]`: the best score of matching `query[..=i]` with
    // `query[i]` on `target[j]`; `from[i * m + j]` is where `query[i - 1]` sat.
    const NONE: i32 = i32::MIN;
    let mut score = vec![NONE; n * m];
    let mut from = vec![usize::MAX; n * m];
    for i in 0..n {
        // The best cell of the previous row at least two columns back: a
        // match with a gap before this one.
        let mut gap_best = (NONE, usize::MAX);
        for j in 0..m {
            if i > 0 && j >= 2 {
                let value = score[(i - 1) * m + j - 2];
                if value > gap_best.0 {
                    gap_best = (value, j - 2);
                }
            }
            let (q, t) = (query[i], target[j].1);
            if !chars_eq_ignore_case(q, t) {
                continue;
            }
            let position = position_bonus(&target, j);
            let local = SCORE_MATCH + position + if q == t { BONUS_EXACT_CASE } else { 0 };
            if i == 0 {
                if position > 0 {
                    score[j] = local;
                }
                continue;
            }
            let mut best = (NONE, usize::MAX);
            if j > 0 {
                let consecutive = score[(i - 1) * m + j - 1];
                if consecutive != NONE {
                    best = (consecutive + BONUS_CONSECUTIVE, j - 1);
                }
            }
            if gap_best.0 > best.0 {
                best = gap_best;
            }
            if best.0 != NONE {
                score[i * m + j] = best.0 + local;
                from[i * m + j] = best.1;
            }
        }
    }

    let last = (n - 1) * m;
    let (mut j, best) = (0..m)
        .map(|j| (j, score[last + j]))
        .fold((usize::MAX, NONE), |acc, cell| if cell.1 > acc.1 { cell } else { acc });
    if best == NONE {
        return None;
    }

    let mut positions = vec![0; n];
    for i in (0..n).rev() {
        positions[i] = j;
        j = from[i * m + j];
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for j in positions {
        let (start, ch) = target[j];
        let end = start + ch.len_utf8();
        match ranges.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => ranges.push(start..end),
        }
    }
    Some(FuzzyMatch {
        score: best,
        ranges,
    })
}

/// The bonus for matching at `target[j]`; 0 for a position inside a word.
fn position_bonus(target: &[(usize, char)], j: usize) -> i32 {
    if j == 0 {
        return BONUS_START;
    }
    let (previous, current) = (target[j - 1].1, target[j].1);
    let after_separator = !previous.is_alphanumeric();
    let hump = current.is_uppercase() && (previous.is_lowercase() || previous.is_numeric());
    if after_separator || hump {
        BONUS_WORD_START
    } else {
        0
    }
}

fn chars_eq_ignore_case(left: char, right: char) -> bool {
    left == right
        || left.eq_ignore_ascii_case(&right)
        || left.to_lowercase().eq(right.to_lowercase())
}

/// Score a completion item: `query` is matched against the item's
/// `filterText`, else its label.
///
/// The returned ranges are byte ranges into the LABEL. When the match ran on a
/// `filterText` that differs from the label, the ranges are carried over only
/// if the label contains the filter text (ignoring case), e.g. a label that
/// adds a prefix or a signature; otherwise nothing is highlighted rather than
/// the wrong characters.
pub fn score_completion(query: &str, item: &CompletionItem) -> Option<FuzzyMatch> {
    let Some(filter_text) = item
        .filter_text
        .as_deref()
        .filter(|filter_text| *filter_text != item.label)
    else {
        return fuzzy_match(query, &item.label);
    };
    let mut matched = fuzzy_match(query, filter_text)?;
    matched.ranges = map_ranges_to_label(&item.label, filter_text, &matched.ranges);
    Some(matched)
}

/// Carry byte ranges in `filter_text` over to `label`, see [`score_completion`].
///
/// Works when one contains the other, ignoring case: a label that decorates
/// the filter text (`•push`, `push(value: T)`) or a filter text that adds a
/// prefix to the label (`.background` for `background`). Matched characters
/// outside the label are dropped.
fn map_ranges_to_label(label: &str, filter_text: &str, ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let filter: Vec<(usize, char)> = filter_text.char_indices().collect();
    let label_chars: Vec<(usize, char)> = label.char_indices().collect();
    // Label char index = filter char index + shift.
    let shift = if let Some(start) = find_ignore_case(&label_chars, &filter) {
        start as isize
    } else if let Some(start) = find_ignore_case(&filter, &label_chars) {
        -(start as isize)
    } else {
        return Vec::new();
    };

    let char_index = |byte: usize| {
        filter
            .iter()
            .position(|&(offset, _)| offset == byte)
            .unwrap_or(filter.len()) as isize
    };
    let label_offset = |ix: isize| {
        let ix = ix.clamp(0, label_chars.len() as isize) as usize;
        label_chars
            .get(ix)
            .map(|&(offset, _)| offset)
            .unwrap_or(label.len())
    };
    ranges
        .iter()
        .map(|range| {
            label_offset(char_index(range.start) + shift)
                ..label_offset(char_index(range.end) + shift)
        })
        .filter(|range| !range.is_empty())
        .collect()
}

/// The char index of the first case-insensitive occurrence of `needle` in `haystack`.
fn find_ignore_case(haystack: &[(usize, char)], needle: &[(usize, char)]) -> Option<usize> {
    let last_start = haystack.len().checked_sub(needle.len())?;
    (0..=last_start).find(|&start| {
        needle
            .iter()
            .zip(&haystack[start..])
            .all(|(&(_, n), &(_, h))| chars_eq_ignore_case(n, h))
    })
}

/// One item that survived filtering, see [`rank_completions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RankedCompletion {
    /// Index of the item in the list that was ranked.
    pub source: usize,
    /// Byte ranges into the item's label to paint as matched.
    pub highlights: Vec<Range<usize>>,
}

/// Filter `items` and rank what matches: score first, then `sortText` (else
/// the label), then the server's order.
///
/// `query_for` gives the text each item is filtered with; usually the word
/// before the caret, longer for items whose edit starts before that word.
pub(crate) fn rank_completions<'a, Q: AsRef<str>>(
    items: impl IntoIterator<Item = &'a CompletionItem>,
    mut query_for: impl FnMut(&CompletionItem) -> Q,
) -> Vec<RankedCompletion> {
    let mut matches: Vec<(i32, &'a CompletionItem, RankedCompletion)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(source, item)| {
            let matched = score_completion(query_for(item).as_ref(), item)?;
            Some((
                matched.score,
                item,
                RankedCompletion {
                    source,
                    highlights: matched.ranges,
                },
            ))
        })
        .collect();
    // A stable sort keeps the server's order among equals.
    matches.sort_by(|(score_a, item_a, _), (score_b, item_b, _)| {
        score_b
            .cmp(score_a)
            .then_with(|| sort_key(item_a).cmp(sort_key(item_b)))
    });
    matches.into_iter().map(|(_, _, ranked)| ranked).collect()
}

fn sort_key(item: &CompletionItem) -> &str {
    item.sort_text.as_deref().unwrap_or(&item.label)
}

/// The row a freshly filtered menu highlights: the first `preselect` item,
/// else the item last picked for this prefix (see [`RecentCompletions`]), else
/// the top row.
pub(crate) fn initial_selection<'a>(
    ranked: impl IntoIterator<Item = &'a CompletionItem> + Clone,
    query: &str,
    recent: Option<&RecentCompletions>,
) -> usize {
    if let Some(ix) = ranked
        .clone()
        .into_iter()
        .position(|item| item.preselect == Some(true))
    {
        return ix;
    }
    recent
        .and_then(|recent| recent.lookup(query))
        .and_then(|label| ranked.into_iter().position(|item| item.label == label))
        .unwrap_or(0)
}

/// How many prefixes [`RecentCompletions`] remembers.
const RECENT_CAPACITY: usize = 500;

/// The completion last accepted for each typed prefix, like VS Code's
/// `recentlyUsedByPrefix` selection mode. Kept in memory for the session, as a
/// global shared by every editor.
#[derive(Debug, Default)]
pub(crate) struct RecentCompletions {
    /// Prefix -> (label, last use).
    by_prefix: HashMap<String, (String, u64)>,
    clock: u64,
}

impl gpui::Global for RecentCompletions {}

impl RecentCompletions {
    /// Remember that `label` was accepted after typing `prefix`.
    pub(crate) fn record(&mut self, prefix: &str, label: &str) {
        if prefix.is_empty() {
            return;
        }
        self.clock += 1;
        self.by_prefix
            .insert(prefix.to_string(), (label.to_string(), self.clock));
        if self.by_prefix.len() > RECENT_CAPACITY {
            let oldest = self
                .by_prefix
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(prefix, _)| prefix.clone());
            if let Some(oldest) = oldest {
                self.by_prefix.remove(&oldest);
            }
        }
    }

    /// The label picked for the longest remembered prefix of `query`.
    pub(crate) fn lookup(&self, query: &str) -> Option<&str> {
        if query.is_empty() {
            return None;
        }
        query
            .char_indices()
            .map(|(ix, ch)| &query[..ix + ch.len_utf8()])
            .rev()
            .find_map(|prefix| self.by_prefix.get(prefix))
            .map(|(label, _)| label.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            ..Default::default()
        }
    }

    fn ranked_labels(query: &str, items: &[CompletionItem]) -> Vec<String> {
        rank_completions(items, |_| query)
            .into_iter()
            .map(|ranked| items[ranked.source].label.clone())
            .collect()
    }

    #[test]
    fn camel_case_humps_match_and_highlight() {
        let matched = fuzzy_match("cra", "createApplication").unwrap();
        assert_eq!(matched.ranges, vec![0..2, 6..7]);
        let matched = fuzzy_match("gEBI", "getElementById").unwrap();
        assert_eq!(matched.ranges, vec![0..1, 3..4, 10..11, 12..13]);
        assert_eq!(fuzzy_match("fb", "foo_bar").unwrap().ranges, vec![0..1, 4..5]);
    }

    #[test]
    fn first_character_must_start_a_word() {
        assert!(fuzzy_match("log", "catalog").is_none());
        assert!(fuzzy_match("c", "description").is_none());
        assert!(fuzzy_match("c", "WebContext").is_some());
        assert!(fuzzy_match("log", "dialog_log").is_some());
        assert!(fuzzy_match("xyz", "x").is_none());
        assert!(fuzzy_match("ab", "ba").is_none());
    }

    #[test]
    fn empty_query_matches_everything() {
        assert_eq!(
            fuzzy_match("", "anything"),
            Some(FuzzyMatch {
                score: 0,
                ranges: Vec::new()
            })
        );
    }

    #[test]
    fn matching_ignores_case_and_rewards_exact_case() {
        let lower = fuzzy_match("foo", "foo").unwrap();
        let upper = fuzzy_match("foo", "Foo").unwrap();
        assert_eq!(upper.ranges, vec![0..3]);
        assert!(lower.score > upper.score);
    }

    #[test]
    fn highlights_multibyte_characters() {
        assert_eq!(fuzzy_match("你世", "你好_世界").unwrap().ranges, vec![0..3, 7..10]);
    }

    #[test]
    fn prefix_beats_word_start_beats_hump() {
        let items = [item("isLogging"), item("my_log"), item("logger"), item("catalog")];
        assert_eq!(
            ranked_labels("log", &items),
            vec!["logger", "my_log", "isLogging"]
        );
    }

    #[test]
    fn consecutive_runs_beat_scattered_matches() {
        // sortText would put `fobar` last; the score decides first.
        let mut contiguous = item("fobar");
        contiguous.sort_text = Some("z".into());
        let items = [item("fooBarBaz"), contiguous];
        assert_eq!(ranked_labels("fob", &items), vec!["fobar", "fooBarBaz"]);

        let items = [item("a_b_c"), item("abc_def")];
        assert_eq!(ranked_labels("abc", &items), vec!["abc_def", "a_b_c"]);
    }

    #[test]
    fn ties_fall_back_to_sort_text_then_server_order() {
        let mut first = item("alpha");
        first.sort_text = Some("2".into());
        let mut second = item("alpine");
        second.sort_text = Some("1".into());
        let third = item("alps");
        let fourth = item("alpaca");
        // All four score the same on "al", so they sort by sortText, else by
        // label: "1" (alpine), "2" (alpha), "alpaca", "alps".
        let items = [first, second, third, fourth];
        assert_eq!(
            ranked_labels("al", &items),
            vec!["alpine", "alpha", "alpaca", "alps"]
        );

        let items = [item("same"), item("same")];
        let ranked = rank_completions(&items, |_| "s");
        assert_eq!(ranked.iter().map(|r| r.source).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn non_matching_items_are_hidden() {
        let items = [item("alpha"), item("beta")];
        assert_eq!(ranked_labels("b", &items), vec!["beta"]);
        assert_eq!(ranked_labels("", &items), vec!["alpha", "beta"]);
    }

    #[test]
    fn filter_text_ranges_map_onto_the_label() {
        let mut signature = item("push(value: T)");
        signature.filter_text = Some("push".into());
        assert_eq!(score_completion("ps", &signature).unwrap().ranges, vec![0..1, 2..3]);

        let mut decorated = item("•Push");
        decorated.filter_text = Some("push".into());
        assert_eq!(
            score_completion("pu", &decorated).unwrap().ranges,
            vec!["•".len().."•Pu".len()]
        );

        let mut unrelated = item("vec![]");
        unrelated.filter_text = Some("macro_vec".into());
        let matched = score_completion("mv", &unrelated).unwrap();
        assert!(matched.ranges.is_empty());

        let mut member = item("background");
        member.filter_text = Some(".background".into());
        assert_eq!(score_completion(".bg", &member).unwrap().ranges, vec![0..1, 4..5]);

        // filterText decides what matches, not the label.
        assert!(score_completion("![", &unrelated).is_none());
    }

    #[test]
    fn selection_prefers_preselect_then_recent_pick() {
        let items = [item("alpha"), item("alpine"), item("alps")];
        let mut recent = RecentCompletions::default();
        assert_eq!(initial_selection(&items, "al", Some(&recent)), 0);

        recent.record("al", "alps");
        assert_eq!(initial_selection(&items, "al", Some(&recent)), 2);
        // A longer query falls back to the longest remembered prefix.
        assert_eq!(initial_selection(&items, "alp", Some(&recent)), 2);
        // An empty query never uses the memory.
        assert_eq!(initial_selection(&items, "", Some(&recent)), 0);
        recent.record("alp", "alpine");
        assert_eq!(initial_selection(&items, "alp", Some(&recent)), 1);
        assert_eq!(initial_selection(&items, "al", Some(&recent)), 2);

        let mut preselected = items.clone();
        preselected[0].preselect = Some(true);
        assert_eq!(initial_selection(&preselected, "al", Some(&recent)), 0);

        // The remembered label must still be in the list.
        recent.record("b", "beta");
        assert_eq!(initial_selection(&items, "b", Some(&recent)), 0);
    }

    #[test]
    fn recent_picks_are_bounded() {
        let mut recent = RecentCompletions::default();
        for ix in 0..=RECENT_CAPACITY {
            recent.record(&format!("p{ix}"), "label");
        }
        assert_eq!(recent.by_prefix.len(), RECENT_CAPACITY);
        assert!(recent.lookup("p0").is_none());
        assert!(recent.lookup(&format!("p{RECENT_CAPACITY}")).is_some());
    }
}
