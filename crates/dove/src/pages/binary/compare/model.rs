//! What frame C1 shows of two builds, decided without a window: the short
//! names the builds go by, the two columns of a function's C lined up line
//! by line with the runs both builds share folded, and the sentences about
//! a pair (the header's facts, how the two were matched, what changed).
//!
//! The C lines are compared here, not by the engine's pair view: the
//! columns show the C the Binary view shows (with the binary's debug
//! information and saved names), so they are lined up on that text. An
//! address differs between builds even where the code doesn't, so each
//! line is compared with its addresses written alike: a matched function
//! as its pair, anything else at an address as one placeholder.

use std::{collections::HashMap, ops::Range, path::Path};

use dove_binary::wire::diff::{Basis, Blocks, Delta, Pair, PairDetail};

/// Lines kept around a change; runs of equal lines longer than that fold.
pub const CONTEXT: usize = 3;
/// Edits past which two texts count as unrelated: one block replaces the
/// other.
const MAX_EDITS: usize = 4_000;

/// The names two builds go by in the tab, the summary and the columns:
/// what tells their paths apart ("2410" and "2412" for notepad-2410.exe
/// and notepad-2412.exe; "v1" and "v2" for v1/enc.exe and v2/enc.exe), or
/// "old" and "new" when nothing does (one file read twice).
pub fn build_labels(old: &Path, new: &Path) -> (String, String) {
    let stem = |path: &Path| path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let (old_stem, new_stem) = (stem(old), stem(new));
    if old_stem != new_stem
        && let Some(labels) = distinct_words(&old_stem, &new_stem)
    {
        return labels;
    }
    // The same name: the deepest folder that differs.
    let folders = |path: &Path| -> Vec<String> {
        path.parent().map(|parent| parent.iter().map(|part| part.to_string_lossy().into_owned()).collect()).unwrap_or_default()
    };
    let (old_folders, new_folders) = (folders(old), folders(new));
    for (a, b) in old_folders.iter().rev().zip(new_folders.iter().rev()) {
        if a != b {
            return (a.clone(), b.clone());
        }
    }
    ("old".to_owned(), "new".to_owned())
}

/// The words of `a` and `b` (split at `-`, `_` and spaces) left once
/// the words both start and end with are taken off; none when one side
/// has nothing left.
fn distinct_words(a: &str, b: &str) -> Option<(String, String)> {
    let split = |text: &str| -> Vec<String> { text.split(['-', '_', ' ']).filter(|word| !word.is_empty()).map(str::to_owned).collect() };
    let (a, b) = (split(a), split(b));
    let lead = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let tail = a[lead..].iter().rev().zip(b[lead..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[lead..a.len() - tail], &b[lead..b.len() - tail]);
    (!a.is_empty() && !b.is_empty()).then(|| (a.join("-"), b.join("-")))
}

/// What a line of one build is compared as: `line` with every address
/// written alike. `0x…` numbers and `_<hex>` name suffixes (`sub_`, `g_`,
/// `loc_`…) that fall in the image are addresses; a matched function's
/// start reads as its pair (`fn#3`), any other address as `@`. Other
/// numbers stay: a changed constant is a change.
pub fn normalise(line: &str, image: &Range<u64>, pairs: &HashMap<u64, usize>) -> String {
    let address = |value: u64| -> Option<String> {
        if let Some(pair) = pairs.get(&value) {
            return Some(format!("fn#{pair}"));
        }
        image.contains(&value).then(|| "@".to_owned())
    };
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let word = &line[start..at];
            let replaced = if let Some(digits) = word.strip_prefix("0x") {
                u64::from_str_radix(digits, 16).ok().and_then(address)
            } else if word.contains('_') {
                // Every `_`-separated part that is an address: `sub_…`,
                // `g_…`, a struct named for its function (`s_140001130_1`).
                let mut moved = false;
                let parts: Vec<String> = word
                    .split('_')
                    .map(|part| {
                        let value = (part.len() >= 6 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
                            .then(|| u64::from_str_radix(part, 16).ok())
                            .flatten();
                        match value.and_then(address) {
                            Some(text) => {
                                moved = true;
                                text
                            }
                            None => part.to_owned(),
                        }
                    })
                    .collect();
                moved.then(|| parts.join("_"))
            } else {
                None
            };
            out.push_str(replaced.as_deref().unwrap_or(word));
        } else {
            let c = line[at..].chars().next().unwrap_or(' ');
            out.push(c);
            at += c.len_utf8();
        }
    }
    out
}

/// One step of a line diff: a line both have, or one side's alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Same(usize, usize),
    Removed(usize),
    Added(usize),
}

/// The shortest edit of `old` into `new` (Myers). Past [`MAX_EDITS`] the
/// two are taken as unrelated: every old line removed, every new one added.
pub fn line_diff<T: PartialEq>(old: &[T], new: &[T]) -> Vec<Edit> {
    // The equal lines at both ends need no search.
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);
    let mut edits: Vec<Edit> = (0..head).map(|i| Edit::Same(i, i)).collect();
    match myers(a, b) {
        Some(middle) => edits.extend(middle.into_iter().map(|edit| match edit {
            Edit::Same(o, n) => Edit::Same(o + head, n + head),
            Edit::Removed(o) => Edit::Removed(o + head),
            Edit::Added(n) => Edit::Added(n + head),
        })),
        None => {
            edits.extend((head..head + a.len()).map(Edit::Removed));
            edits.extend((head..head + b.len()).map(Edit::Added));
        }
    }
    edits.extend((0..tail).map(|i| Edit::Same(old.len() - tail + i, new.len() - tail + i)));
    edits
}

fn myers<T: PartialEq>(old: &[T], new: &[T]) -> Option<Vec<Edit>> {
    let (n, m) = (old.len() as isize, new.len() as isize);
    let limit = ((n + m) as usize).min(MAX_EDITS) as isize;
    let offset = limit + 1;
    let mut v = vec![0isize; 2 * limit as usize + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'search: for d in 0..=limit {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let index = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[index - 1] < v[index + 1]) { v[index + 1] } else { v[index - 1] + 1 };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x >= n && y >= m {
                found = Some(d);
                break 'search;
            }
            k += 2;
        }
    }
    let distance = found?;
    let mut edits = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=distance).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let at = |k: isize| (k + offset) as usize;
        let previous_k = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) { k + 1 } else { k - 1 };
        let previous_x = v[at(previous_k)];
        let previous_y = previous_x - previous_k;
        while x > previous_x && y > previous_y {
            x -= 1;
            y -= 1;
            edits.push(Edit::Same(x as usize, y as usize));
        }
        if x == previous_x {
            y -= 1;
            edits.push(Edit::Added(y as usize));
        } else {
            x -= 1;
            edits.push(Edit::Removed(x as usize));
        }
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        edits.push(Edit::Same(x as usize, y as usize));
    }
    edits.reverse();
    Some(edits)
}

/// What one side of a row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell {
    /// A line both builds have.
    Same(usize),
    /// A line only this build has (red on the old side, green on the new).
    Changed(usize),
    /// Nothing: the other side has a line here.
    Blank,
}

/// A row of the two columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Line {
        old: Cell,
        new: Cell,
    },
    /// Equal lines folded: each side's line range (0-based, end excluded).
    Fold {
        old: Range<usize>,
        new: Range<usize>,
    },
}

/// The rows of the two columns: changed lines side by side (the k-th
/// removed beside the k-th added of a run, the rest beside blanks), equal
/// runs folded but for [`CONTEXT`] lines next to a change.
pub fn rows(edits: &[Edit]) -> Vec<Row> {
    let changed: Vec<bool> = edits.iter().map(|edit| !matches!(edit, Edit::Same(..))).collect();
    let mut keep = vec![false; edits.len()];
    for (at, _) in changed.iter().enumerate().filter(|(_, changed)| **changed) {
        let low = at.saturating_sub(CONTEXT);
        let high = (at + CONTEXT + 1).min(edits.len());
        keep[low..high].iter_mut().for_each(|slot| *slot = true);
    }
    let mut rows = Vec::new();
    let mut at = 0;
    while at < edits.len() {
        if !keep[at] {
            let end = (at..edits.len()).find(|i| keep[*i]).unwrap_or(edits.len());
            let (Edit::Same(o0, n0), Edit::Same(o1, n1)) = (edits[at], edits[end - 1]) else { unreachable!("only equal lines fold") };
            rows.push(Row::Fold { old: o0..o1 + 1, new: n0..n1 + 1 });
            at = end;
            continue;
        }
        match edits[at] {
            Edit::Same(o, n) => {
                rows.push(Row::Line { old: Cell::Same(o), new: Cell::Same(n) });
                at += 1;
            }
            _ => {
                let end = (at..edits.len()).find(|i| matches!(edits[*i], Edit::Same(..))).unwrap_or(edits.len());
                let removed: Vec<usize> =
                    edits[at..end].iter().filter_map(|edit| if let Edit::Removed(o) = edit { Some(*o) } else { None }).collect();
                let added: Vec<usize> =
                    edits[at..end].iter().filter_map(|edit| if let Edit::Added(n) = edit { Some(*n) } else { None }).collect();
                for k in 0..removed.len().max(added.len()) {
                    rows.push(Row::Line {
                        old: removed.get(k).map_or(Cell::Blank, |o| Cell::Changed(*o)),
                        new: added.get(k).map_or(Cell::Blank, |n| Cell::Changed(*n)),
                    });
                }
                at = end;
            }
        }
    }
    rows
}

/// A fold's words on one side: "lines 1–34 are the same".
pub fn fold_label(lines: &Range<usize>) -> String {
    match lines.len() {
        1 => format!("line {} is the same", lines.start + 1),
        _ => format!("lines {}–{} are the same", lines.start + 1, lines.end),
    }
}

/// An address difference in the design's words: "0x80", "-0x20".
fn offset_label(offset: i128) -> String {
    match offset < 0 {
        true => format!("-0x{:x}", offset.unsigned_abs()),
        false => format!("0x{offset:x}"),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The header's facts about a pair: "1 block added · addresses moved by
/// 0x80".
pub fn pair_facts(pair: &Pair, blocks: Option<&Blocks>) -> String {
    let mut facts = Vec::new();
    if let Some(blocks) = blocks {
        for (n, word) in [(blocks.added, "added"), (blocks.removed, "removed"), (blocks.changed, "changed")] {
            if n > 0 {
                facts.push(format!("{} {word}", count(n, "block", "blocks")));
            }
        }
    }
    match pair.moved_by() {
        0 => facts.push("same address".to_owned()),
        moved => facts.push(format!("addresses moved by {}", offset_label(moved))),
    }
    facts.join(" · ")
}

/// "How the two were matched": what the match rests on, then what the
/// pair shares, then that it is inferred.
pub fn how_matched(pair: &Pair, detail: Option<&PairDetail>) -> String {
    let mut shared = Vec::new();
    let evidence = pair.evidence;
    match (pair.basis.clone(), evidence.callers, evidence.callees) {
        (Basis::Name, ..) => shared.push(format!("The same name, {}", pair.new.title())),
        (Basis::ImportThunk, ..) => shared.push("Thunks of the same import".to_owned()),
        (Basis::ExactCode, ..) => shared.push("The same code".to_owned()),
        (_, true, true) => shared.push("Same callers and callees".to_owned()),
        (_, true, false) => shared.push("Same callers".to_owned()),
        (_, false, true) => shared.push("Same callees".to_owned()),
        _ if evidence.gap => shared.push("The same place between matched functions".to_owned()),
        _ => {}
    }
    if let Some(detail) = detail {
        let blocks = &detail.blocks;
        if blocks.new_blocks > 0 {
            shared.push(format!("{} of {} blocks with the same shape", blocks.unchanged, blocks.new_blocks));
        }
        if detail.strings.is_empty() {
            shared.push("the same strings".to_owned());
        }
    }
    if evidence.signature {
        shared.push("the same signature".to_owned());
    }
    let mut text = match shared.len() {
        0 => String::new(),
        1 => format!("{}. ", shared[0]),
        _ => {
            let last = shared.pop().unwrap_or_default();
            format!("{}, and {last}. ", shared.join(", "))
        }
    };
    text.push_str(&match pair.moved_by() {
        0 => "That makes this the same function, at the same address.".to_owned(),
        moved => format!("That makes this the same function, moved by {} bytes.", offset_label(moved)),
    });
    text.push_str(match pair.basis {
        Basis::Name | Basis::ImportThunk => " The names are read from the files.",
        _ => " The match is inferred.",
    });
    text
}

/// A function a pair view's call list names, as the C names it: the
/// engine writes an unpaired one as "new function 0x… (unmatched)"; a
/// paired one goes by a label only the engine can read (`fn_4`), so none.
fn call_name(item: &str) -> Option<String> {
    if let Some(rest) = item.strip_prefix("new function ").or_else(|| item.strip_prefix("old function ")) {
        let address = rest.split_whitespace().next()?.strip_prefix("0x")?;
        return Some(format!("sub_{address}"));
    }
    let paired = item.strip_prefix("fn_").is_some_and(|digits| digits.chars().all(|c| c.is_ascii_digit()));
    (!paired && !item.contains(' ')).then(|| item.to_owned())
}

fn names(delta_items: &[String]) -> Vec<String> {
    delta_items.iter().filter_map(|item| call_name(item)).collect()
}

fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// What changed, in words drawn from the pair view alone (the summary
/// until, or unless, the model explains it): calls, strings and constants
/// one build has and the other hasn't.
pub fn change_facts(new_label: &str, detail: &PairDetail) -> String {
    let mut parts = Vec::new();
    let calls_added = names(&detail.calls.added);
    if !calls_added.is_empty() {
        parts.push(format!("calls {}", list(&calls_added)));
    }
    let calls_removed = names(&detail.calls.removed);
    if !calls_removed.is_empty() {
        parts.push(format!("no longer calls {}", list(&calls_removed)));
    }
    let quoted = |delta: &Delta, added: bool| -> Vec<String> {
        let items = if added { &delta.added } else { &delta.removed };
        items.iter().take(3).map(|item| format!("\"{item}\"")).collect()
    };
    if detail.strings.added_total > 0 {
        parts.push(format!("uses {}", list(&quoted(&detail.strings, true))));
    }
    if detail.strings.removed_total > 0 {
        parts.push(format!("no longer uses {}", list(&quoted(&detail.strings, false))));
    }
    if detail.constants.added_total + detail.constants.removed_total > 0 {
        let n = detail.constants.added_total + detail.constants.removed_total;
        parts.push(format!("differs in {}", count(n, "constant", "constants")));
    }
    if parts.is_empty() {
        let (old, new) = detail.instructions;
        return format!("{new_label} has {} where the other build has {old}.", count(new, "instruction", "instructions"));
    }
    format!("{new_label} {}.", list(&parts))
}

/// The status bar's words for the comparison: "6 changed", "3 added",
/// "1 removed".
pub fn status_words(changed: usize, added: usize, removed: usize) -> Vec<String> {
    vec![format!("{changed} changed"), format!("{added} added"), format!("{removed} removed")]
}

/// "Matched 518 functions in 1.9 s".
pub fn matched_line(matched: usize, seconds: f32) -> String {
    format!("Matched {} in {seconds:.1} s", count(matched, "function", "functions"))
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_binary::wire::diff::{Evidence, Function};

    use super::*;

    fn pair(old: u64, new: u64) -> Pair {
        Pair {
            old: Function { address: old, ..Function::default() },
            new: Function { address: new, name: Some("detect_encoding".into()), ..Function::default() },
            similarity: 870,
            evidence: Evidence { callers: true, callees: true, ..Evidence::default() },
            ..Pair::default()
        }
    }

    #[test]
    fn builds_go_by_what_tells_them_apart() {
        let labels = |a: &str, b: &str| build_labels(Path::new(a), Path::new(b));
        assert_eq!(labels("bin/notepad-2410.exe", "bin/notepad-2412.exe"), ("2410".into(), "2412".into()));
        assert_eq!(labels("C:/b/v1/enc.exe", "C:/b/v2/enc.exe"), ("v1".into(), "v2".into()));
        assert_eq!(labels("app_1.2.0_x64.dll", "app_1.3.0_x64.dll"), ("1.2.0".into(), "1.3.0".into()));
        assert_eq!(labels("bin/notepad.exe", "bin/notepad.exe"), ("old".into(), "new".into()), "one file read twice");
        assert_eq!(labels("a/tool.exe", "a/tool-new.exe"), ("old".into(), "new".into()), "one side has nothing of its own");
    }

    #[test]
    fn addresses_compare_alike_and_constants_do_not() {
        let image = 0x140000000..0x150000000;
        let old_pairs = HashMap::from([(0x140023ae0, 7)]);
        let new_pairs = HashMap::from([(0x140023b60, 7)]);
        let old = normalise("    encoding = sub_140023ae0(rsp - 0x418, g_14002a010);", &image, &old_pairs);
        let new = normalise("    encoding = sub_140023b60(rsp - 0x418, g_14002a090);", &image, &new_pairs);
        assert_eq!(old, "    encoding = sub_fn#7(rsp - 0x418, g_@);");
        assert_eq!(old, new, "moved addresses are no change");
        assert_ne!(normalise("if (v6 == 0xfeff)", &image, &old_pairs), normalise("if (v6 == 0xfffe)", &image, &old_pairs));
        assert_eq!(normalise("goto loc_14000cb18;", &image, &old_pairs), "goto loc_@;");
        assert_eq!(normalise("struct s_140023ae0_1 v2;", &image, &old_pairs), "struct s_fn#7_1 v2;", "a type named for its function");
        assert_eq!(normalise("v_1 = 0xffffffffffffffff;", &image, &old_pairs), "v_1 = 0xffffffffffffffff;");
    }

    #[test]
    fn the_diff_rebuilds_both_texts_with_the_fewest_edits() {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
        for (a, b, distance) in [("a b c a b b a", "c b a b a c", 5), ("x", "x", 0), ("a b", "c d", 4), ("a b c d", "a c d e", 2)] {
            let (old, new) = (words(a), words(b));
            let edits = line_diff(&old, &new);
            let (mut left, mut right) = (Vec::new(), Vec::new());
            for edit in &edits {
                match *edit {
                    Edit::Same(o, n) => {
                        assert_eq!(old[o], new[n]);
                        left.push(old[o].clone());
                        right.push(new[n].clone());
                    }
                    Edit::Removed(o) => left.push(old[o].clone()),
                    Edit::Added(n) => right.push(new[n].clone()),
                }
            }
            assert_eq!((left, right), (old, new));
            assert_eq!(edits.iter().filter(|edit| !matches!(edit, Edit::Same(..))).count(), distance, "{a} -> {b}");
        }
        assert_eq!(line_diff::<String>(&[], &[]), []);
    }

    #[test]
    fn c1s_columns_fold_equal_runs_and_put_added_lines_beside_blanks() {
        // C1: 61 old lines, two lines added after line 45 of 63.
        let old: Vec<usize> = (0..61).collect();
        let mut new = old.clone();
        new.splice(45..45, [1000, 1001]);
        let rows = rows(&line_diff(&old, &new));
        assert_eq!(rows.first(), Some(&Row::Fold { old: 0..42, new: 0..42 }));
        assert_eq!(rows[1], Row::Line { old: Cell::Same(42), new: Cell::Same(42) });
        assert_eq!(rows[4], Row::Line { old: Cell::Blank, new: Cell::Changed(45) });
        assert_eq!(rows[5], Row::Line { old: Cell::Blank, new: Cell::Changed(46) });
        assert_eq!(rows[6], Row::Line { old: Cell::Same(45), new: Cell::Same(47) });
        assert_eq!(rows.last(), Some(&Row::Fold { old: 48..61, new: 50..63 }));
        assert_eq!(rows.len(), 1 + 3 + 2 + 3 + 1);
        assert_eq!(fold_label(&(0..34)), "lines 1–34 are the same");
        assert_eq!(fold_label(&(48..61)), "lines 49–61 are the same");

        // A changed line sits beside its new version; the extra old line
        // beside a blank.
        let rows = super::rows(&line_diff(&[1, 2, 3], &[1, 9]));
        assert_eq!(rows[1], Row::Line { old: Cell::Changed(1), new: Cell::Changed(1) });
        assert_eq!(rows[2], Row::Line { old: Cell::Changed(2), new: Cell::Blank });
    }

    #[test]
    fn a_pair_reads_as_the_design_writes_it() {
        let back = pair(0x1400010f0, 0x1400010d0);
        let pair = pair(0x14000ca20, 0x14000caa0);
        let blocks = Blocks { old_blocks: 46, new_blocks: 47, unchanged: 41, added: 1, ..Blocks::default() };
        assert_eq!(pair_facts(&pair, Some(&blocks)), "1 block added · addresses moved by 0x80");
        let detail = PairDetail {
            status: dove_binary::wire::Status::Complete,
            pair: Some(pair.clone()),
            blocks,
            calls: Delta { added: vec!["new function 0x14002b110 (unmatched)".into(), "fn_4".into()], added_total: 2, ..Delta::default() },
            strings: Delta::default(),
            constants: Delta::default(),
            instructions: (120, 126),
            unpaired: None,
            preparing: None,
            message: None,
        };
        assert_eq!(
            how_matched(&pair, Some(&detail)),
            "Same callers and callees, 41 of 47 blocks with the same shape, and the same strings. \
             That makes this the same function, moved by 0x80 bytes. The match is inferred."
        );
        assert_eq!(change_facts("2412", &detail), "2412 calls sub_14002b110.");
        assert_eq!(pair_facts(&back, None), "addresses moved by -0x20");
        assert_eq!(matched_line(518, 1.94), "Matched 518 functions in 1.9 s");
        assert_eq!(status_words(6, 3, 1).join(" · "), "6 changed · 3 added · 1 removed");
    }
}
