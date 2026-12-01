//! Fuzzy matching for the palette and the file filter, on nucleo.
//!
//! Nucleo scores like fzf: bonuses for matches at word starts (after
//! whitespace, delimiters, `_`, `.` or a camelCase step) and for runs of
//! consecutive characters, penalties for the gaps between them. So a
//! contiguous or word-prefix match beats a scattered subsequence one, and
//! for labelled candidates a match on the label beats one that needs the
//! detail.

use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};

/// A ranked candidate: its index in the input and the score of its match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub ix: usize,
    /// Nucleo's score: higher is better, comparable across calls. For
    /// labelled candidates it is the label's score, 0 when only the detail
    /// matched. Always 0 for an empty query.
    pub score: u32,
}

/// Rank `candidates` against `query`, best first, keeping at most `limit`.
/// Returns indexes into `candidates`. An empty query keeps the input order.
pub fn rank<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    paths: bool,
    limit: usize,
) -> Vec<usize> {
    sorted(query, candidates, paths, limit, Scorer::plain)
        .into_iter()
        .map(|scored| scored.ix)
        .collect()
}

/// [`rank`], with each candidate's score.
pub fn rank_scored<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    paths: bool,
    limit: usize,
) -> Vec<Hit> {
    sorted(query, candidates, paths, limit, Scorer::plain)
        .into_iter()
        .map(Scored::hit)
        .collect()
}

/// Rank `(label, text)` candidates against `query`, best first, keeping at
/// most `limit`; `text` is everything a candidate matches on (its label and
/// detail). Every match on the label alone ranks above every match that
/// needs the rest of the text, and those must contain each query word as
/// written: a scattered subsequence through a long description matches
/// almost anything ("orch" in "…on-device LLM…"). An empty query keeps the
/// input order.
pub fn rank_labeled<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = (&'a str, &'a str)>,
    limit: usize,
) -> Vec<Hit> {
    const LABEL_TIER: u64 = 1 << 32;
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    sorted(query, candidates, false, limit, |scorer, (label, text)| {
        match scorer.score(label) {
            Some(score) => Some((LABEL_TIER | u64::from(score), score)),
            None => {
                let lower = text.to_lowercase();
                if !words.iter().all(|word| lower.contains(word.as_str())) {
                    return None;
                }
                scorer.score(text).map(|score| (u64::from(score), 0))
            }
        }
    })
    .into_iter()
    .map(Scored::hit)
    .collect()
}

/// Something rankable; its text length breaks score ties (shorter first).
trait Candidate: Copy {
    fn tie_len(self) -> usize;
}

impl Candidate for &str {
    fn tie_len(self) -> usize {
        str::len(self)
    }
}

impl Candidate for (&str, &str) {
    fn tie_len(self) -> usize {
        str::len(self.0)
    }
}

struct Scorer {
    matcher: Matcher,
    pattern: Pattern,
    buffer: Vec<char>,
}

impl Scorer {
    fn score(&mut self, haystack: &str) -> Option<u32> {
        self.pattern
            .score(Utf32Str::new(haystack, &mut self.buffer), &mut self.matcher)
    }

    /// A plain candidate's sort key and score: just its score.
    fn plain(&mut self, candidate: &str) -> Option<(u64, u32)> {
        self.score(candidate).map(|score| (u64::from(score), score))
    }
}

struct Scored {
    /// Sort key, higher first.
    key: u64,
    score: u32,
    len: usize,
    ix: usize,
}

impl Scored {
    fn hit(self) -> Hit {
        Hit {
            ix: self.ix,
            score: self.score,
        }
    }
}

/// Score every candidate with `score` (a sort key and the reported score,
/// or `None` when it does not match) and sort the matches best first.
fn sorted<C: Candidate>(
    query: &str,
    candidates: impl IntoIterator<Item = C>,
    paths: bool,
    limit: usize,
    mut score: impl FnMut(&mut Scorer, C) -> Option<(u64, u32)>,
) -> Vec<Scored> {
    let query = query.trim();
    if query.is_empty() {
        return candidates
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(ix, _)| Scored {
                key: 0,
                score: 0,
                len: 0,
                ix,
            })
            .collect();
    }
    let config = if paths {
        Config::DEFAULT.match_paths()
    } else {
        Config::DEFAULT
    };
    let mut scorer = Scorer {
        matcher: Matcher::new(config),
        pattern: Pattern::parse(query, CaseMatching::Smart, Normalization::Smart),
        buffer: Vec::new(),
    };
    let mut scored: Vec<Scored> = candidates
        .into_iter()
        .enumerate()
        .filter_map(|(ix, candidate)| {
            score(&mut scorer, candidate).map(|(key, score)| Scored {
                key,
                score,
                len: candidate.tie_len(),
                ix,
            })
        })
        .collect();
    // Higher key first; shorter candidates, then input order, break ties.
    scored.sort_unstable_by(|a, b| b.key.cmp(&a.key).then(a.len.cmp(&b.len)).then(a.ix.cmp(&b.ix)));
    scored.truncate(limit);
    scored
}

#[cfg(test)]
mod tests {
    use super::{rank, rank_labeled};

    /// Position of `label` in the ranking of labelled `candidates`.
    fn position(query: &str, candidates: &[(&str, &str)], label: &str) -> Option<usize> {
        let ranked = rank_labeled(query, candidates.iter().copied(), usize::MAX);
        ranked.iter().position(|hit| candidates[hit.ix].0 == label)
    }

    #[test]
    fn ranks_subsequence_matches() {
        let files = ["crates/dove/src/main.rs", "README.md", "crates/dove-terminal/src/lib.rs"];
        let ranked = rank("main", files.iter().copied(), true, 10);
        assert_eq!(ranked, vec![0]);
        let ranked = rank("dtl", files.iter().copied(), true, 10);
        assert_eq!(ranked.first(), Some(&2));
        assert_eq!(rank("", files.iter().copied(), true, 2), vec![0, 1]);
    }

    #[test]
    fn word_prefix_beats_scattered_match() {
        let commands = [
            (
                "New terminal: split right",
                "New terminal: split right beside the focused pane",
            ),
            ("Nest overview", "Nest overview every block as a card"),
        ];
        assert_eq!(position("nest", &commands, "Nest overview"), Some(0));
        assert_eq!(position("nest", &commands, "New terminal: split right"), Some(1));
    }

    #[test]
    fn contiguous_label_match_ranks_first() {
        let commands = [
            ("Toggle git panel", "Toggle git panel"),
            ("New terminal", "New terminal pwsh"),
        ];
        let new_terminal = position("term", &commands, "New terminal");
        assert_eq!(new_terminal, Some(0));
        let toggle = position("term", &commands, "Toggle git panel");
        assert!(toggle.is_none_or(|toggle| toggle > 0));
    }

    #[test]
    fn label_matches_beat_detail_matches() {
        let commands = [
            ("Terminal: split down", "Terminal: split down below the focused pane"),
            ("Maximize pane", "Maximize pane"),
        ];
        assert_eq!(position("pane", &commands, "Maximize pane"), Some(0));
        // A detail-only match still matches, below the label ones.
        assert_eq!(position("pane", &commands, "Terminal: split down"), Some(1));
        let ranked = rank_labeled("pane", commands.iter().copied(), usize::MAX);
        assert_eq!(ranked[1].score, 0);
    }

    #[test]
    fn scattered_detail_does_not_match() {
        let commands = [
            ("Orchestration view", "Orchestration view the run's lead, its workers"),
            ("New siGit Code agent", "New siGit Code agent Local-first, runs on your machine with on-device LLMs"),
        ];
        assert_eq!(position("orch", &commands, "Orchestration view"), Some(0));
        assert_eq!(position("orch", &commands, "New siGit Code agent"), None);
        // The detail still matches when it contains every word.
        assert_eq!(position("local first", &commands, "New siGit Code agent"), Some(0));
        assert_eq!(position("device", &commands, "New siGit Code agent"), Some(0));
    }

    #[test]
    fn path_word_starts_beat_scattered_match() {
        let files = [
            "crates/dove/src/markdown/parse.rs",
            "docs/migration_archive/rust_setup.md",
            "crates/dove/src/main.rs",
        ];
        let ranked = rank("mars", files.iter().copied(), true, 10);
        assert_eq!(ranked.first(), Some(&2));
    }
}
