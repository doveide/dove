//! What an edit result shows of a changed file: the changed lines in the
//! new numbering with a line of context, the lines that open the blocks
//! they sit in, and the changed spans.

use std::collections::BTreeSet;

use super::diff;
use crate::tools::{numbered, util, view};

/// Unchanged lines shown on each side of a change: one is enough to see
/// where it joins; the enclosing block's opening line adds the rest.
const CONTEXT: u32 = 1;
/// An added run longer than this shows its first and last few lines only:
/// the agent wrote them and needs to see the seams, not its own text again.
const LONG_RUN: u32 = 8;
/// Lines kept at each end of a long run.
const EDGE: u32 = 3;
/// Rows one file's preview shows: about 60 rows is a screen, beyond which
/// a read of the file serves better.
const MAX_ROWS: usize = 60;

pub struct Preview {
    pub body: String,
    /// Changed lines in the new numbering: added runs, and the line after
    /// each pure removal.
    pub changed: Vec<(u32, u32)>,
}

/// The changed spans of `old` → `new` (LF texts), in the new numbering.
pub fn changed(old: &str, new: &str) -> Vec<(u32, u32)> {
    let total = util::split_lines(new).len() as u32;
    let mut spans: Vec<(u32, u32)> = Vec::new();
    let mut line = 0u32;
    let mut removed_at: Option<u32> = None;
    for run in diff::line_runs(old, new) {
        if run.removed {
            removed_at = Some((line + 1).min(total.max(1)));
        } else if run.added {
            spans.push((line + 1, line + run.count));
            line += run.count;
            removed_at = None;
        } else {
            if let Some(at) = removed_at.take() {
                spans.push((at, at));
            }
            line += run.count;
        }
    }
    if let Some(at) = removed_at {
        spans.push((at, at));
    }
    spans
}

pub fn preview(old: &str, new: &str) -> Preview {
    let lines = util::split_lines(new);
    let total = lines.len() as u32;
    let changed = changed(old, new);
    if total == 0 {
        return Preview { body: "(the file is now empty)".into(), changed };
    }
    let mut window = BTreeSet::new();
    for &(first, last) in &changed {
        let long = last - first + 1 > LONG_RUN;
        for n in first.saturating_sub(CONTEXT).max(1)..=(last + CONTEXT).min(total) {
            if long && n >= first + EDGE && n + EDGE <= last {
                continue;
            }
            window.insert(n);
        }
    }
    let mut rows = window.clone();
    if (window.len() as u32) < total {
        rows.extend(view::block_context(&lines, &window));
    }
    let mut more = 0usize;
    if rows.len() > MAX_ROWS {
        more = rows.len() - MAX_ROWS;
        rows = rows.into_iter().take(MAX_ROWS).collect();
    }
    let (mut body, _) = numbered::rows(&lines, &rows);
    if more > 0 {
        body.push_str(&format!("\n… {more} more rows; read the file to see them"));
    }
    Preview { body, changed }
}
