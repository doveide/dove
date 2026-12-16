//! Which C line each instruction belongs to (A4's `line N`), from the
//! decompile's evidence. The engine cites, per line, its call
//! instructions, the branch deciding its condition and its lowest cited
//! instruction; nothing maps every instruction. So:
//! - a call or condition branch belongs to the line citing it;
//! - a lowest cited instruction belongs to the first line citing it,
//!   unless several lines cite it as their lowest (the prologue every
//!   frame access goes back to), which says nothing about it;
//! - what comes before the first instruction a line cites is the
//!   prologue (frame and cookie setup): no line's;
//! - any other instruction belongs to the next mapped instruction before
//!   the flow changes (the setup of a call's arguments belongs to the
//!   call), else to the last one before it.

use std::collections::HashMap;

use dove_binary::wire::decompile::PseudoLine;

/// A listed instruction, for the mapping: where it starts and whether the
/// flow leaves it (a branch or return ends the run it can join).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub address: u64,
    pub ends_run: bool,
    /// A branch lands on it: it starts a run.
    pub starts_run: bool,
}

/// A source address cited as the lowest of more lines than this is the
/// frame setup, not a line's own instruction.
const SHARED_SOURCE: usize = 2;

/// The 1-based C line of each row, when one is known.
pub fn lines_of(rows: &[Row], lines: &[PseudoLine]) -> Vec<Option<usize>> {
    let mut exact: HashMap<u64, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        for span in line.call_sites.iter().chain(line.control.iter()) {
            exact.entry(span.address).or_insert(index + 1);
        }
    }
    let mut sources: HashMap<u64, (usize, usize)> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(source) = &line.source {
            sources.entry(source.address).or_insert((index + 1, 0)).1 += 1;
        }
    }
    for (address, (line, count)) in sources {
        if count <= SHARED_SOURCE {
            exact.entry(address).or_insert(line);
        }
    }
    let mut out: Vec<Option<usize>> = rows.iter().map(|row| exact.get(&row.address).copied()).collect();
    // Before the first instruction a line cites: the prologue, no line's.
    let first = out.iter().position(Option::is_some).unwrap_or(rows.len());
    // Forward: the next mapped row of the same run.
    let mut next: Option<usize> = None;
    let mut forward = vec![None; rows.len()];
    for index in (0..rows.len()).rev() {
        if rows[index].ends_run {
            next = None;
        }
        if out[index].is_some() {
            next = out[index];
        }
        forward[index] = next;
        if rows[index].starts_run {
            next = None;
        }
    }
    let mut last: Option<usize> = None;
    for (index, row) in rows.iter().enumerate() {
        if row.starts_run && out[index].is_none() {
            last = None;
        }
        if out[index].is_none() && index >= first {
            out[index] = forward[index].or(last);
        }
        last = out[index].or(last);
        if row.ends_run {
            last = None;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use dove_binary::wire::decompile::SourceSpan;

    use super::*;

    fn span(address: u64) -> SourceSpan {
        SourceSpan { address, size: 1, ..SourceSpan::default() }
    }

    fn line(source: Option<u64>, calls: &[u64], control: Option<u64>) -> PseudoLine {
        PseudoLine {
            source: source.map(span),
            call_sites: calls.iter().copied().map(span).collect(),
            control: control.map(span),
            ..PseudoLine::default()
        }
    }

    fn row(address: u64) -> Row {
        Row { address, ends_run: false, starts_run: false }
    }

    #[test]
    fn arguments_belong_to_their_call_and_a_branch_to_its_condition() {
        // A function opening a file and reading it, cited as the engine does.
        let lines = vec![
            line(None, &[], None),                 // 1 signature
            line(Some(0x3d), &[], None),           // 2 v1 = g_…
            line(Some(0x34), &[0x5c], None),       // 3 v2 = CreateFileW(…)
            line(Some(0x5c), &[], Some(0x6f)),     // 4 if (v2 != -1) {
            line(Some(0x1a), &[], None),           // 5 local = 0
            line(Some(0x1a), &[0x93], Some(0x9a)), // 6 if (ReadFile(…))
            line(Some(0x1a), &[], None),           // 7 v3 = local
        ];
        let mut rows: Vec<Row> =
            [0x1a, 0x22, 0x34, 0x3d, 0x42, 0x5c, 0x63, 0x6f, 0x75, 0x8a, 0x93, 0x9a, 0xa0].into_iter().map(row).collect();
        rows[7].ends_run = true; // je after the cmp
        rows[11].ends_run = true;
        let mapped = lines_of(&rows, &lines);
        // 0x1a is every frame access's lowest instruction: no line of its
        // own; it and 0x22 come before any cited one: the prologue.
        assert_eq!(mapped[..2], [None, None]);
        assert_eq!(mapped[2], Some(3), "the call's lowest cited instruction");
        assert_eq!(mapped[3], Some(2));
        assert_eq!(mapped[4], Some(3), "argument setup belongs to the call");
        assert_eq!(mapped[5], Some(3), "the call itself");
        assert_eq!(mapped[6], Some(4), "the compare before the branch");
        assert_eq!(mapped[7], Some(4), "the branch deciding the condition");
        assert_eq!(mapped[8], Some(6), "after a branch: the next call's line");
        assert_eq!(mapped[10], Some(6));
        assert_eq!(mapped[11], Some(6));
        assert_eq!(mapped[12], None, "nothing after the last branch says");
    }

    #[test]
    fn a_run_ends_at_a_branch_target() {
        let lines = vec![line(Some(0x10), &[], None), line(Some(0x20), &[], None)];
        let mut rows: Vec<Row> = [0x10, 0x14, 0x18, 0x20].into_iter().map(row).collect();
        rows[2].starts_run = true;
        let mapped = lines_of(&rows, &lines);
        assert_eq!(mapped, [Some(1), Some(1), Some(2), Some(2)]);
    }
}
