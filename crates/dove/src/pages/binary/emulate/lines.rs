//! The last run on the C, decided without a window: which lines ran, how
//! each condition went, what each call on a line gave, and the line the
//! function returned from.
//!
//! The only tie between the C and the code is the instructions each line
//! cites (its lowest one, `source`; its calls; its branch, `control`), and
//! the compiler shares code between lines: several lines cite one
//! instruction (a `v1 = 2;` reached from three places, the prologue that
//! sets up a buffer), so an instruction that ran does not say which of its
//! lines did. The structure of the C settles it: a line ran when an
//! instruction it cites ran and every block holding it was entered. A
//! block was entered when a line of its own (one citing an instruction no
//! other line cites) ran; else when the chain's next condition says its
//! own condition failed; and not at all when nothing it cites ran.

use std::collections::{BTreeMap, HashMap};

use dove_binary::wire::{
    decompile::PseudoLine,
    emulate::{CallKind, Ran, Run, StopReason, signed_or_hex},
};

/// What a line's badge says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Badge {
    /// A condition: how it went (`false`, `true`, `true 3 of 4`).
    Branch(String),
    /// A call on the line (`ReadFile gave 0 (stub)`, `returned 0`).
    Call(String),
    /// The run ended on the line (`stopped at CreateFileW`).
    Stopped(String),
    /// The function returned from the line (`returned 3`).
    Returned(String),
}

impl Badge {
    pub fn text(&self) -> &str {
        match self {
            Badge::Branch(text) | Badge::Call(text) | Badge::Stopped(text) | Badge::Returned(text) => text,
        }
    }
}

/// One line of the last run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineRun {
    /// Index of the line (from 0).
    pub index: usize,
    pub badge: Option<Badge>,
    /// The line the run returned from (or stopped on): lit whole.
    pub last: bool,
}

/// How a block of the C is entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Head {
    /// `if (…) {`, `} else if (…) {`, `while (…) {`, `for (…) {`.
    Condition { chained: bool },
    /// `} else {`.
    Else,
    /// A `case N:` or `default:` of a `switch`, to the next one.
    Case,
}

/// A block: the line that opens it and the lines inside.
#[derive(Clone, Debug)]
struct Block {
    head: usize,
    kind: Head,
    body: std::ops::Range<usize>,
    /// The block before it in an `if` / `else if` / `else` chain.
    previous: Option<usize>,
    /// Times the block was entered, when the run tells.
    entered: Option<u32>,
    /// Times its condition was evaluated.
    evaluated: u32,
}

fn head_of(text: &str) -> Option<Head> {
    let text = text.trim();
    if !text.ends_with('{') {
        return None;
    }
    let (chained, rest) = match text.strip_prefix("} else") {
        Some(rest) => (true, rest.trim_start()),
        None => (false, text),
    };
    if chained && rest == "{" {
        return Some(Head::Else);
    }
    let condition = ["if (", "if(", "while (", "while(", "for (", "for("].iter().any(|start| rest.starts_with(start));
    let loops = rest.starts_with("while") || rest.starts_with("for");
    condition.then_some(Head::Condition { chained: chained && !loops })
}

/// The blocks of `lines`, in line order; one whose end is on a page not
/// loaded yet is left out.
fn blocks(lines: &[PseudoLine]) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    // Open blocks: their index in `blocks`, and the brace depth inside them.
    let mut open: Vec<(usize, i32)> = Vec::new();
    let mut depth = 0i32;
    let mut pending: Vec<usize> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.shown();
        let head = head_of(text);
        // A `} else …{` line closes the block before it and opens the next.
        for c in text.chars() {
            match c {
                '{' => depth += 1,
                '}' => {
                    if let Some((block, inside)) = open.last().copied()
                        && inside == depth
                    {
                        blocks[block].body.end = index;
                        open.pop();
                        pending.push(block);
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        match head {
            Some(kind) => {
                let previous = match kind {
                    Head::Else | Head::Condition { chained: true } => pending.last().copied(),
                    // `head_of` never gives a label: sections come after.
                    Head::Condition { chained: false } | Head::Case => None,
                };
                blocks.push(Block { head: index, kind, body: index + 1..lines.len(), previous, entered: None, evaluated: 0 });
                open.push((blocks.len() - 1, depth));
            }
            None => pending.clear(),
        }
    }
    let unfinished: Vec<usize> = open.iter().map(|(block, _)| *block).collect();
    let mut blocks: Vec<Option<Block>> =
        blocks.into_iter().enumerate().map(|(index, block)| (!unfinished.contains(&index)).then_some(block)).collect();
    // A switch's sections end where the next label or the switch's brace
    // comes back to the label's indent.
    let indent = |text: &str| text.len() - text.trim_start().len();
    for (index, line) in lines.iter().enumerate() {
        let text = line.shown();
        let label = text.trim();
        if !((label.starts_with("case ") && label.ends_with(':')) || label == "default:") {
            continue;
        }
        let end = lines.iter().enumerate().skip(index + 1).find(|(_, other)| {
            let other = other.shown();
            !other.trim().is_empty() && indent(other) <= indent(text)
        });
        if let Some((end, _)) = end {
            blocks.push(Some(Block { head: index, kind: Head::Case, body: index + 1..end, previous: None, entered: None, evaluated: 0 }));
        }
    }
    // Outer blocks first (by their first line); chains keep pointing at
    // the same blocks.
    let mut order: Vec<usize> = (0..blocks.len()).filter(|index| blocks[*index].is_some()).collect();
    order.sort_by_key(|index| blocks[*index].as_ref().map_or(0, |block| block.head));
    let moved: HashMap<usize, usize> = order.iter().enumerate().map(|(new, old)| (*old, new)).collect();
    order
        .iter()
        .filter_map(|index| blocks[*index].take())
        .map(|mut block| {
            block.previous = block.previous.and_then(|previous| moved.get(&previous).copied());
            block
        })
        .collect()
}

/// Times the instructions a line cites ran: the most of any of them.
fn count_at(addresses: &[(u64, u64)], ran: &Ran) -> u32 {
    addresses
        .iter()
        .filter_map(|(address, size)| ran.counts.range(*address..*address + (*size).max(1)).map(|(_, count)| *count).max())
        .max()
        .unwrap_or(0)
}

/// The last run, line by line: only the lines it touched.
pub fn line_runs(lines: &[PseudoLine], run: &Run) -> Vec<LineRun> {
    let ran = run.ran();
    let cited: Vec<Vec<(u64, u64)>> =
        lines.iter().map(|line| line.cited().iter().map(|span| (span.address, span.size)).collect()).collect();
    let mut citing: HashMap<u64, usize> = HashMap::new();
    for addresses in &cited {
        for (address, _) in addresses {
            *citing.entry(*address).or_default() += 1;
        }
    }
    // Times what a line cites ran, and what only it cites.
    let any: Vec<u32> = cited.iter().map(|addresses| count_at(addresses, &ran)).collect();
    let own: Vec<Option<u32>> = cited
        .iter()
        .map(|addresses| {
            let own: Vec<(u64, u64)> = addresses.iter().copied().filter(|(address, _)| citing[address] == 1).collect();
            (!own.is_empty()).then(|| count_at(&own, &ran))
        })
        .collect();
    // The branch a condition's line cites, else all it cites.
    let condition_count = |index: usize| match &lines[index].control {
        Some(control) => count_at(&[(control.address, control.size)], &ran),
        None => any[index],
    };

    let mut blocks = blocks(lines);
    // Outer blocks come first: a block's head is gated by the blocks
    // around it, decided before it.
    let closed = |blocks: &[Block], index: usize| blocks.iter().any(|block| block.body.contains(&index) && block.entered == Some(0));
    for at in 0..blocks.len() {
        let head = blocks[at].head;
        let body = blocks[at].body.clone();
        let own_lines: Vec<u32> = body.clone().filter_map(|line| own[line]).collect();
        let cites_anything = body.clone().any(|line| !cited[line].is_empty());
        let shut = closed(&blocks, head);
        if blocks[at].kind == Head::Case {
            // Nothing says which label the switch jumped to but the lines
            // of the section itself.
            blocks[at].entered =
                if shut || (cites_anything && body.clone().all(|line| any[line] == 0)) { Some(0) } else { own_lines.iter().copied().max() };
            blocks[at].evaluated = blocks[at].entered.unwrap_or(0);
            continue;
        }
        let evaluated = if shut {
            0
        } else {
            match blocks[at].kind {
                Head::Condition { .. } => condition_count(head),
                // An `else` is reached as often as the condition before it failed.
                Head::Else => blocks[at].previous.and_then(|previous| failed(&blocks[previous])).unwrap_or(0),
                Head::Case => 0,
            }
        };
        blocks[at].evaluated = evaluated;
        blocks[at].entered = if evaluated == 0 {
            Some(0)
        } else if blocks[at].kind == Head::Else && blocks[at].previous.is_some() {
            Some(evaluated)
        } else if let Some(entered) = own_lines.iter().copied().max().filter(|_| !own_lines.is_empty()) {
            Some(entered.min(evaluated))
        } else if cites_anything && body.clone().all(|line| any[line] == 0) {
            Some(0)
        } else {
            None
        };
    }
    // A chained condition that ran says the one before it failed that
    // often; fill in what the bodies could not tell.
    for at in 0..blocks.len() {
        if blocks[at].entered.is_none()
            && let Some(next) =
                blocks.iter().position(|block| block.previous == Some(at) && matches!(block.kind, Head::Condition { chained: true }))
            && !closed(&blocks, blocks[next].head)
        {
            let failed = condition_count(blocks[next].head);
            blocks[at].entered = Some(blocks[at].evaluated.saturating_sub(failed));
        }
    }

    let gated = |index: usize| !closed(&blocks, index);
    let mut ran_line: Vec<bool> = (0..lines.len()).map(|index| any[index] > 0 && gated(index)).collect();
    // A condition ran when it was evaluated: its other instructions (the
    // value it tests) may be shared with lines before it.
    for block in &blocks {
        if let Head::Condition { .. } = block.kind {
            ran_line[block.head] = block.evaluated > 0;
        }
    }
    // In a block the run can't tell was entered, a line whose every
    // instruction other lines share may not have run: it isn't claimed.
    for block in blocks.iter().filter(|block| block.entered.is_none()) {
        for line in block.body.clone() {
            if own[line].is_none_or(|count| count == 0) {
                ran_line[line] = false;
            }
        }
    }
    let mut badges: BTreeMap<usize, Badge> = BTreeMap::new();
    for block in &blocks {
        if let (Head::Condition { .. }, Some(entered)) = (block.kind, block.entered)
            && block.evaluated > 0
        {
            let words = match entered {
                0 => "false".to_owned(),
                entered if entered >= block.evaluated => "true".to_owned(),
                entered => format!("true {entered} of {}", block.evaluated),
            };
            badges.insert(block.head, Badge::Branch(words));
        }
    }
    // Calls the function itself made (a callee's own calls are on its C):
    // the last on each line says what it gave.
    for call in run.calls.iter().filter(|call| call.caller_depth() == 0) {
        let Some(index) =
            (0..lines.len()).find(|index| ran_line[*index] && lines[*index].call_sites.iter().any(|site| site.contains(call.at)))
        else {
            continue;
        };
        let callee = call.callee();
        let words = match &call.kind {
            CallKind::Emulated => run.call_returned(call).map(|value| format!("returned {}", signed_or_hex(value))),
            CallKind::Stub => call.returned.map(|value| format!("{callee} gave {} (stub)", signed_or_hex(value))),
            CallKind::Builtin => call.returned.map(|value| format!("{callee} gave {} (built-in)", signed_or_hex(value))),
            CallKind::Unknown => call.returned.map(|value| format!("{callee} gave {}", signed_or_hex(value))),
            CallKind::Stopped | CallKind::StubStop | CallKind::Other(_) => None,
        };
        if let Some(words) = words {
            badges.insert(index, Badge::Call(words));
        }
    }

    let mut last = None;
    match &run.stop {
        Some(stop) if stop.reason == StopReason::Returned => {
            let returns: Vec<usize> = (0..lines.len()).filter(|index| ran_line[*index] && is_return(&lines[*index])).collect();
            let from = match returns.as_slice() {
                [only] => Some(*only),
                _ => ran.order.iter().rev().find_map(|at| returns.iter().copied().find(|index| lines[*index].cites(*at))),
            };
            if let (Some(index), Some(returned)) = (from, run.returned) {
                badges.insert(index, Badge::Returned(format!("returned {}", returned.words())));
                last = Some(index);
            }
        }
        Some(stop) => {
            let at = stop.at.and_then(|at| (0..lines.len()).find(|index| gated(*index) && lines[*index].cites(at)));
            if let Some(index) = at {
                let words = match (&stop.reason, &stop.name) {
                    (StopReason::StoppedAtCall, Some(name)) => format!("stopped at {name}"),
                    (StopReason::Reached, _) => "reached".to_owned(),
                    _ => "stopped here".to_owned(),
                };
                badges.insert(index, Badge::Stopped(words));
                last = Some(index);
            }
        }
        None => {}
    }

    // The function's first line (its name and parameters) cites nothing:
    // it ran when its entry did.
    let opening = lines.iter().position(|line| {
        let text = line.shown();
        !text.starts_with(char::is_whitespace) && !text.starts_with("//") && text.trim_end().ends_with('{')
    });
    let entry_ran = run.function.is_some_and(|entry| ran.counts.contains_key(&entry));

    let shown: Vec<usize> =
        (0..lines.len()).filter(|index| ran_line[*index] || badges.contains_key(index) || (entry_ran && opening == Some(*index))).collect();
    shown.into_iter().map(|index| LineRun { index, badge: badges.remove(&index), last: last == Some(index) }).collect()
}

/// How often a condition's block was not entered, when known.
fn failed(block: &Block) -> Option<u32> {
    block.entered.map(|entered| block.evaluated.saturating_sub(entered))
}

/// A `return` statement's line.
fn is_return(line: &PseudoLine) -> bool {
    let text = line.shown().trim_start();
    text.starts_with("return ") || text.starts_with("return;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::prelude::rust_2024::test;

    /// A detect-encoding function, hand-written in the shape of what the engine
    /// gives with evidence: each line's text, `source`, branch and calls
    /// (addresses less 0x10000). Lines share instructions as compiled code does.
    const SAMPLE: &[(&str, Option<u64>, Option<u64>, &[u64])] = &[
        ("// assumes: microsoft_x64", None, None, &[]),
        ("uint64_t detect(const uint16_t* rcx) {", None, None, &[]),
        ("    uint32_t flags;", None, None, &[]),
        ("    uint32_t v1 = g_default;", Some(0x10c), None, &[]),
        ("    uint64_t v2 = open_input(rcx, 0x80000000, 1, 0, 3, 0x80, 0);", Some(0x108), None, &[0x110]),
        ("    if (v2 != 0xffffffffffffffff) {", Some(0x110), Some(0x114), &[]),
        ("        got = 0;", Some(0x104), None, &[]),
        ("        if ((int32_t)read_block(v2, buf, 0x400, &got, 0) > 0) {", Some(0x104), Some(0x11c), &[0x118]),
        ("            uint32_t v3 = got;", Some(0x104), None, &[]),
        ("            if (v3 != 0) {", Some(0x120), Some(0x124), &[]),
        ("                v1 = g_default;", Some(0x128), None, &[]),
        ("                if (v3 > 1) {", Some(0x120), Some(0x12c), &[]),
        ("                    uint32_t v4 = *(uint16_t*)buf;", Some(0x104), None, &[]),
        ("                    if (v4 == 0xbbef) {", Some(0x130), Some(0x134), &[]),
        (
            "                        if (v3 > 2) v1 = (uint64_t)(*(uint8_t*)(buf + 2) == 0xbf ? 4 : g_default);",
            Some(0x104),
            Some(0x164),
            &[],
        ),
        ("                    } else if (v4 == 0xfeff) {", Some(0x130), Some(0x138), &[]),
        ("                        v1 = 2;", Some(0x150), None, &[]),
        ("                    } else if (v4 == 0xfffe) {", Some(0x130), Some(0x13c), &[]),
        ("                        v1 = 3;", Some(0x160), None, &[]),
        ("                    } else {", None, None, &[]),
        ("                        flags = 0xffffffff;", Some(0x104), None, &[]),
        ("                        if ((uint32_t)looks_wide(buf, v3, &flags) == 0) {", Some(0x104), Some(0x144), &[0x140]),
        ("                            v1 = ((0 - (uint32_t)((uint32_t)utf8_valid(buf, v3) > 0)) & 4) + 1;", Some(0x104), None, &[0x158]),
        ("                        } else if (flags != 2) {", Some(0x104), Some(0x148), &[]),
        ("                            v1 = 2;", Some(0x150), None, &[]),
        ("                        } else if ((int32_t)v3 < 0x64) {", Some(0x120), Some(0x14c), &[]),
        ("                            v1 = ((0 - (uint32_t)((uint32_t)utf8_valid(buf, v3) > 0)) & 4) + 1;", Some(0x104), None, &[0x158]),
        ("                        } else {", None, None, &[]),
        ("                            v1 = 2;", Some(0x150), None, &[]),
        ("                        }", None, None, &[]),
        ("                    }", None, None, &[]),
        ("                }", None, None, &[]),
        ("            }", None, None, &[]),
        ("        }", None, None, &[]),
        ("        close_input(v2);", Some(0x110), None, &[0x168]),
        ("    }", None, None, &[]),
        ("    return v1;", Some(0x16c), None, &[]),
        ("}", None, None, &[]),
    ];

    const BASE: u64 = 0x10000;

    fn sample() -> Vec<PseudoLine> {
        SAMPLE
            .iter()
            .map(|(text, source, control, calls)| {
                let mut line = json!({"text": text});
                if let Some(source) = source {
                    line["source"] = json!({"address": format!("0x{:x}", BASE + source), "bytes": "90"});
                }
                if let Some(control) = control {
                    line["control_address"] = json!(format!("0x{:x}", BASE + control));
                }
                line["call_sites"] = calls.iter().map(|at| json!({"address": format!("0x{:x}", BASE + at), "bytes": "ff15"})).collect();
                PseudoLine::parse(&line).0
            })
            .collect()
    }

    /// The instructions the engine ran in the function's own frame: the
    /// input is 8 bytes with no mark; looks_wide is stubbed to 0.
    /// (Less 0x10000.)
    const RAN: &[u64] = &[
        0x100, 0x104, 0x108, 0x10c, 0x110, 0x114, 0x118, 0x11c, 0x120, 0x124, 0x128, 0x12c, 0x130, 0x134, 0x138, 0x13c, 0x140, 0x144,
        0x154, 0x158, 0x15c, 0x168, 0x16c,
    ];

    fn sample_run(coverage: bool) -> Run {
        let address = |offset: u64| format!("0x{:x}", BASE + offset);
        let mut reply = json!({
            "status": "complete", "function": {"address": address(0x100)}, "stop": {"reason": "returned"}, "instructions": 95,
            "return": {"rax": "0x5"},
            "calls": {"rows": [
                {"at": address(0x110), "target": "0x7ffe00000980", "kind": "stub", "depth": 0, "name": "open_input", "returned": "0x40"},
                {"at": address(0x118), "target": "0x7ffe00000990", "kind": "stub", "depth": 0, "name": "read_block", "returned": "0x1"},
                {"at": address(0x140), "target": "0x7ffe000007b0", "kind": "stub", "depth": 0, "name": "looks_wide", "returned": "0x0"},
                {"at": address(0x158), "target": "0x11ae0", "kind": "emulated", "depth": 1},
                {"at": "0x11aff", "target": "0x7ffe00000e40", "kind": "stub", "depth": 1, "name": "to_wide", "returned": "0x7"},
                {"at": address(0x168), "target": "0x7ffe000009e0", "kind": "stub", "depth": 0, "name": "close_input", "returned": "0x1"}
            ], "total": 6},
            "trace": [
                {"at": address(0x158), "wrote": {"rsp": "0x7fefffffeb88"}},
                {"at": "0x11ae0", "wrote": {}},
                {"at": "0x11b10", "wrote": {"rax": "0x1"}},
                {"at": "0x11b1c", "wrote": {"rsp": "0x7fefffffeb90"}},
                {"at": address(0x15c), "wrote": {"rax": "0xffffffff"}},
                {"at": address(0x16c), "wrote": {"rax": "0x5"}}
            ]
        });
        if coverage {
            reply["coverage"] = json!({"instructions": RAN.iter().map(|at| json!({"at": address(*at), "count": 1})).collect::<Vec<Value>>(),
                                       "jumps": [{"from": address(0x144), "to": address(0x154), "count": 1}], "truncated": false});
        }
        Run::parse(&reply)
    }

    #[test]
    fn a_run_marks_the_lines_that_ran_and_how_each_went() {
        let lines = sample();
        let runs = line_runs(&lines, &sample_run(true));
        let shown: Vec<(usize, Option<&str>)> = runs.iter().map(|line| (line.index, line.badge.as_ref().map(Badge::text))).collect();
        assert_eq!(
            shown,
            [
                (1, None),
                (3, None),
                (4, Some("open_input gave 64 (stub)")),
                (5, Some("true")),
                (6, None),
                (7, Some("read_block gave 1 (stub)")),
                (8, None),
                (9, Some("true")),
                (10, None),
                (11, Some("true")),
                (12, None),
                (13, Some("false")),
                (15, Some("false")),
                (17, Some("false")),
                (20, None),
                (21, Some("looks_wide gave 0 (stub)")),
                (22, Some("returned 1")),
                (34, Some("close_input gave 1 (stub)")),
                (36, Some("returned 5")),
            ]
        );
        assert!(runs.iter().all(|line| line.last == (line.index == 36)));
        // The second call of utf8_valid shares its instruction with the
        // first, but its `else if` never ran.
        assert!(!runs.iter().any(|line| line.index == 26 || line.index == 16 || line.index == 24));
    }

    #[test]
    fn a_condition_entered_some_of_the_times_says_so() {
        let lines: Vec<PseudoLine> = [
            json!({"text": "    while (v1 < v2) {", "source": {"address": "0x10", "bytes": "90"}}),
            json!({"text": "        v1 += 1;", "source": {"address": "0x20", "bytes": "90"}}),
            json!({"text": "    }"}),
        ]
        .iter()
        .map(|value| PseudoLine::parse(value).0)
        .collect();
        let reply = json!({"status": "complete", "stop": {"reason": "returned"}, "instructions": 9,
            "coverage": {"instructions": [{"at": "0x10", "count": 4}, {"at": "0x20", "count": 3}], "jumps": [], "truncated": false}});
        let runs = line_runs(&lines, &Run::parse(&reply));
        assert_eq!(runs[0].badge, Some(Badge::Branch("true 3 of 4".into())));
        assert_eq!(runs.len(), 2);
    }

    #[test]
    fn a_run_that_stopped_marks_where() {
        let reply = json!({"status": "partial", "function": {"address": "0x10100"},
            "stop": {"reason": "stopped_at_call", "at": "0x10110", "name": "open_input"}, "instructions": 15,
            "coverage": {"instructions": RAN[..5].iter().map(|at| json!({"at": format!("0x{:x}", BASE + at), "count": 1})).collect::<Vec<Value>>(),
                         "jumps": [], "truncated": false}});
        let runs = line_runs(&sample(), &Run::parse(&reply));
        let stopped = runs.iter().find(|line| line.last).unwrap();
        assert_eq!((stopped.index, stopped.badge.clone()), (4, Some(Badge::Stopped("stopped at open_input".into()))));
        assert!(runs.iter().all(|line| line.index <= 6), "nothing past the call ran: {runs:?}");
    }

    /// `adjust_sample` of the test fixture `switch-O0.dll` as the engine
    /// decompiles it: every statement cites the function's first
    /// instruction (its lowest), the switch its jump. Run with 3 and 10.
    #[test]
    fn a_switch_claims_no_case_the_run_cannot_tell() {
        let mut texts = vec![
            ("uint64_t adjust_sample(uint32_t rcx, uint32_t rdx) {", None),
            ("    local_8 = rcx;", Some(0x180001000u64)),
            ("    uint32_t v1 = local_8 & 7;", Some(0x180001000)),
            ("    switch (v1) {", Some(0x180001010)),
        ];
        for (case, body) in [("    case 0:", "        local_4 = local_c | 0x52;"), ("    case 3:", "        local_4 = local_c & 0x733;")] {
            texts.extend([(case, None), (body, Some(0x180001000)), ("        return local_4;", Some(0x180001000))]);
        }
        texts.extend([("    default:", None), ("        return local_4;", Some(0x180001000)), ("    }", None), ("}", None)]);
        let lines: Vec<PseudoLine> = texts
            .iter()
            .map(|(text, source)| {
                let mut line = json!({"text": text});
                if let Some(source) = source {
                    line["source"] = json!({"address": format!("0x{source:x}"), "bytes": "4883ec18", "size": 4});
                }
                PseudoLine::parse(&line).0
            })
            .collect();
        let ran = [0x180001000u64, 0x180001004, 0x180001010, 0x180001030, 0x180001057, 0x1800010a1, 0x1800010a9];
        let reply = json!({"status": "complete", "function": {"address": "0x180001000", "name": "adjust_sample"},
            "stop": {"reason": "returned"}, "instructions": 21, "return": {"rax": "0x2"},
            "coverage": {"instructions": ran.iter().map(|at| json!({"at": format!("0x{at:x}"), "count": 1})).collect::<Vec<Value>>(),
                         "jumps": [{"from": "0x180001030", "to": "0x180001057", "count": 1}], "truncated": false}});
        let runs = line_runs(&lines, &Run::parse(&reply));
        let shown: Vec<usize> = runs.iter().map(|line| line.index).collect();
        // The lines before the switch ran; which case did is not in the C.
        assert_eq!(shown, [0, 1, 2, 3]);
        assert!(runs.iter().all(|line| line.badge.is_none()));
    }

    #[test]
    fn blocks_follow_the_braces_and_the_chains() {
        let lines = sample();
        let found: Vec<(usize, Head, std::ops::Range<usize>, Option<usize>)> =
            blocks(&lines).iter().map(|block| (block.head, block.kind, block.body.clone(), block.previous)).collect();
        let chained = Head::Condition { chained: true };
        let plain = Head::Condition { chained: false };
        assert!(found.contains(&(13, plain, 14..15, None)));
        assert!(found.contains(&(15, chained, 16..17, Some(found.iter().position(|block| block.0 == 13).unwrap()))));
        assert!(found.iter().any(|block| block.0 == 19 && block.1 == Head::Else && block.2 == (20..30)));
        assert!(found.contains(&(5, plain, 6..35, None)));
    }
}
