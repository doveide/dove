//! Which added line each removed line of a changed block turned into.
//!
//! Lines are compared by the words and punctuation they share, weighted by
//! length, so `}` and `});` count for little and two long statements that
//! differ in one call count for a lot. The pairs never cross (a later removed
//! line never pairs with an earlier added line), which is what lets a
//! side-by-side view put each pair on one row.

use std::ops::Range;

use crate::lines::LineIndex;
use crate::words::{TokenKind, same_ignoring_whitespace, tokens};
use crate::{Pair, fnv1a};

/// Blocks with up to this many removed × added lines are paired exactly.
/// Larger ones only consider added lines near the same relative position in
/// the block, which keeps a rewrite of thousands of lines linear.
const PAIR_CELLS: usize = 1 << 16;

/// The least distance, in lines either way, that a large block looks for a
/// partner.
const MIN_REACH: usize = 4;

/// What pairing two lines is worth beyond their resemblance, so that lines
/// with nothing in common still pair when no better partner exists.
const PAIRING_BONUS: f64 = 1e-6;

/// Maximum non-whitespace tokens hashed per line when scoring line pairing.
/// Wide lines (e.g. 32 KB–1 MB TSV rows or minified JS) are sampled from their
/// leading tokens so `Signatures` stays bounded in time and memory.
const MAX_LINE_TOKENS: usize = 256;

/// Maximum total signature tokens stored for one side of a single block.
/// Blocks larger than this skip weighted-LCS pairing to prevent multi-GB OOM.
const MAX_BLOCK_TOKENS: usize = 200_000;

/// The words and punctuation of a run of lines as sorted `(hash, length)`
/// lists, one per line.
struct Signatures {
    tokens: Vec<(u64, u32)>,
    /// Where each line's tokens start in `tokens`, then its length.
    starts: Vec<usize>,
    /// The summed token lengths of each line.
    weights: Vec<u32>,
}

impl Signatures {
    fn new(text: &str, lines: &LineIndex, range: Range<usize>) -> Option<Self> {
        let mut signatures = Self { tokens: Vec::new(), starts: vec![0], weights: Vec::with_capacity(range.len()) };
        for line in range {
            let content = lines.line(text, line);
            let start = signatures.tokens.len();
            signatures.tokens.extend(
                tokens(content)
                    .filter(|(kind, _)| *kind != TokenKind::Space)
                    .take(MAX_LINE_TOKENS)
                    .map(|(_, token)| (fnv1a(0, content[token.clone()].as_bytes()), token.len().min(u32::MAX as usize) as u32)),
            );
            if signatures.tokens.len() > MAX_BLOCK_TOKENS {
                return None;
            }
            signatures.tokens[start..].sort_unstable();
            let weight: u32 = signatures.tokens[start..].iter().fold(0u32, |acc, &(_, length)| acc.saturating_add(length));
            signatures.weights.push(weight);
            signatures.starts.push(signatures.tokens.len());
        }
        Some(signatures)
    }

    fn line(&self, line: usize) -> &[(u64, u32)] {
        &self.tokens[self.starts[line]..self.starts[line + 1]]
    }
}

/// How alike two lines are, from 0 (nothing shared) to 1 (the same tokens):
/// twice the shared token text over the token text of both. `None` when one
/// line is blank and the other is not: those never pair.
fn resemblance(old: &Signatures, old_line: usize, new: &Signatures, new_line: usize) -> Option<f64> {
    let (old_weight, new_weight) = (old.weights[old_line], new.weights[new_line]);
    if old_weight == 0 || new_weight == 0 {
        return (old_weight == new_weight).then_some(1.0);
    }
    let (mut a, mut b) = (old.line(old_line).iter().peekable(), new.line(new_line).iter().peekable());
    let mut shared = 0u64;
    while let (Some(&&x), Some(&&y)) = (a.peek(), b.peek()) {
        match x.cmp(&y) {
            std::cmp::Ordering::Less => _ = a.next(),
            std::cmp::Ordering::Greater => _ = b.next(),
            std::cmp::Ordering::Equal => {
                shared += u64::from(x.1);
                a.next();
                b.next();
            }
        }
    }
    Some((2 * shared) as f64 / (u64::from(old_weight) + u64::from(new_weight)) as f64)
}

/// Pair the removed lines `old_range` with the added lines `new_range` of one
/// block. The pairs come back in order, and are in order on both sides.
pub(crate) fn pair_lines(
    old: &str,
    old_lines: &LineIndex,
    old_range: Range<usize>,
    new: &str,
    new_lines: &LineIndex,
    new_range: Range<usize>,
) -> Vec<Pair> {
    if old_range.is_empty() || new_range.is_empty() {
        return Vec::new();
    }
    // Skip lopsided huge blocks where the diagonal band cannot connect adjacent
    // rows anyway, avoiding massive wasted tokenization of the longer side.
    let (rows, columns) = (old_range.len(), new_range.len());
    if rows.saturating_mul(columns) > PAIR_CELLS {
        let reach = (PAIR_CELLS / rows / 2).max(MIN_REACH);
        if columns / rows > reach.saturating_mul(2) + 1 {
            return Vec::new();
        }
    }
    let (Some(old_signatures), Some(new_signatures)) =
        (Signatures::new(old, old_lines, old_range.clone()), Signatures::new(new, new_lines, new_range.clone()))
    else {
        return Vec::new();
    };
    let matched = best_matching(rows, columns, |i, j| resemblance(&old_signatures, i, &new_signatures, j));
    matched
        .into_iter()
        .map(|(i, j)| {
            let (old_line, new_line) = (old_range.start + i, new_range.start + j);
            Pair {
                old: old_line,
                new: new_line,
                whitespace_only: same_ignoring_whitespace(old_lines.line(old, old_line), new_lines.line(new, new_line)),
            }
        })
        .collect()
}

/// The non-crossing set of `(row, column)` pairs with the greatest total
/// worth, where `worth(row, column)` is `None` for a pair that is not
/// allowed. Ties go to the pairs nearest the start.
///
/// This is the alignment recurrence of an LCS, with resemblance in place of
/// equality. For large inputs only a band around the diagonal is filled in.
fn best_matching(rows: usize, columns: usize, worth: impl Fn(usize, usize) -> Option<f64>) -> Vec<(usize, usize)> {
    const UP: u8 = 0;
    const LEFT: u8 = 1;
    const DIAGONAL: u8 = 2;

    let exact = rows.saturating_mul(columns) <= PAIR_CELLS;
    let reach = if exact { columns } else { (PAIR_CELLS / rows / 2).max(MIN_REACH) };
    // The columns filled in on row `row` (rows and columns here count lines
    // consumed, so they run to `rows` and `columns` inclusive).
    let band = |row: usize| -> (usize, usize) {
        let centre = (row as u128 * columns as u128 / rows as u128) as usize;
        (centre.saturating_sub(reach), centre.saturating_add(reach).min(columns))
    };

    let mut moves: Vec<u8> = Vec::new();
    let mut move_rows: Vec<usize> = Vec::with_capacity(rows + 2);
    let (low, high) = band(0);
    let mut above: Vec<f64> = vec![0.0; high - low + 1];
    let mut above_band = (low, high);
    move_rows.push(0);
    moves.resize(above.len(), UP);
    let mut current: Vec<f64> = Vec::new();
    for row in 1..=rows {
        let (low, high) = band(row);
        move_rows.push(moves.len());
        current.clear();
        for column in low..=high {
            let mut best = above[column.min(above_band.1) - above_band.0];
            let mut chosen = UP;
            if column > low && current[column - 1 - low] > best {
                best = current[column - 1 - low];
                chosen = LEFT;
            }
            if column > above_band.0
                && column - 1 <= above_band.1
                && let Some(worth) = worth(row - 1, column - 1)
            {
                let paired = above[column - 1 - above_band.0] + worth + PAIRING_BONUS;
                if paired > best {
                    best = paired;
                    chosen = DIAGONAL;
                }
            }
            current.push(best);
            moves.push(chosen);
        }
        std::mem::swap(&mut above, &mut current);
        above_band = (low, high);
    }

    let mut pairs = Vec::new();
    let (mut row, mut column) = (rows, columns);
    while row > 0 {
        let (low, _) = band(row);
        match moves[move_rows[row] + column - low] {
            DIAGONAL => {
                pairs.push((row - 1, column - 1));
                row -= 1;
                column -= 1;
            }
            LEFT => column -= 1,
            _ => {
                row -= 1;
                column = column.min(band(row).1);
            }
        }
    }
    pairs.reverse();
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn pairs(old: &str, new: &str) -> Vec<(usize, usize)> {
        let (old_lines, new_lines) = (LineIndex::new(old), LineIndex::new(new));
        pair_lines(old, &old_lines, 0..old_lines.len(), new, &new_lines, 0..new_lines.len())
            .iter()
            .map(|pair| (pair.old, pair.new))
            .collect()
    }

    #[test]
    fn lines_pair_with_the_line_they_most_resemble() {
        let old = "const style = getTokenStyleObject(token);\nreturn render(style);\n";
        let new = "import { extra } from './extra';\nconst style = token.htmlStyle ?? getTokenStyleObject(token);\nreturn render(style, extra);\n";
        assert_eq!(pairs(old, new), [(0, 1), (1, 2)]);
    }

    #[test]
    fn pairs_never_cross() {
        // Each old line resembles the other position's new line; only one
        // of the two crossing pairs can be kept, the stronger one.
        let old = "alpha beta gamma delta\nshort one\n";
        let new = "short one two three\nalpha beta gamma delta epsilon\n";
        assert_eq!(pairs(old, new), [(0, 1)]);
    }

    #[test]
    fn unrelated_lines_still_pair_but_blank_lines_only_with_blank_lines() {
        assert_eq!(pairs("fn main() {\n", "let x = compute()?;\n"), [(0, 0)]);
        assert_eq!(pairs("remove_me();\n", "\nsomething_else();\n"), [(0, 1)]);
        assert_eq!(pairs("\n", "\n\n"), [(0, 0)]);
        assert_eq!(pairs("code();\n", "\n"), []);
    }

    #[test]
    fn whitespace_only_pairs_are_marked() {
        let (old, new) = ("    foo(a,b);\nbar();\n", "\tfoo(a, b);\nbaz();\n");
        let (old_lines, new_lines) = (LineIndex::new(old), LineIndex::new(new));
        let pairs = pair_lines(old, &old_lines, 0..2, new, &new_lines, 0..2);
        assert_eq!(pairs.iter().map(|pair| pair.whitespace_only).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn a_huge_block_is_paired_within_reach_of_the_diagonal() {
        // 3000 × 3000 is far past the exact limit; every line has an obvious
        // partner on the diagonal and must find it.
        let old: String = (0..3000).map(|n| format!("let value_{n} = compute_{n}(input);\n")).collect();
        let new: String = (0..3000).map(|n| format!("let value_{n} = compute_{n}(input, extra);\n")).collect();
        let pairs = pairs(&old, &new);
        assert_eq!(pairs.len(), 3000);
        assert!(pairs.iter().all(|&(old, new)| old == new));
    }

    #[test]
    fn a_lopsided_huge_block_still_gives_ordered_pairs() {
        let old: String = (0..40).map(|n| format!("unique_old_{n}();\n")).collect();
        let new: String = (0..50_000).map(|n| format!("unique_new_{n}();\n")).collect();
        let pairs = pairs(&old, &new);
        assert!(pairs.len() <= 40);
        assert!(pairs.windows(2).all(|pair| pair[0].0 < pair[1].0 && pair[0].1 < pair[1].1));
    }
}
