//! Staging: every change of a call worked out in memory, against the files
//! as they are, before anything is written. Changes to one file are grouped:
//! numbered (`lines`) and named (`block`) changes all refer to the version
//! the agent read and are applied together; text changes (`replace`,
//! `diff`) then apply in order to the result; a move comes last. A call
//! lands whole or not at all: when a change can't apply, nothing is
//! written, and the refusal names the changes that would apply (with their
//! lines) beside why the others don't.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

use super::{
    args::{BlockOp, Entry, Kind, LineChange, Pair, text_lines},
    block::{self, Lookup},
    diff,
    outcome::{Failure, kind},
    render,
    replace::{self, quote},
    udiff::{self, Hunk},
    version::file_version,
};
use crate::tools::{ToolCx, numbered, util};

/// Rows a refusal shows of one block or range: enough to see a function's
/// head and tail, not a page.
const REFUSAL_ROWS: u32 = 24;

/// What becomes of one file.
pub enum Outcome {
    Write { text: String, bytes: Vec<u8> },
    Delete,
    Move { abs: PathBuf, key: PathBuf, display: String, text: Option<String>, bytes: Vec<u8> },
}

pub struct Staged {
    pub abs: PathBuf,
    pub key: PathBuf,
    pub display: String,
    pub before: Option<Vec<u8>>,
    pub old_text: Option<String>,
    pub old_version: Option<String>,
    pub outcome: Outcome,
    pub notes: Vec<String>,
}

/// A change that would apply: its entry and its index there, and either
/// its lines in the file as it is (numbered and named changes, `last <
/// first` for an insertion before `first`) or the index of the text it
/// applied to in the texts the file went through.
struct Landed<'p> {
    planned: &'p Planned<'p>,
    index: usize,
    span: Option<(u32, u32)>,
    before: usize,
}

impl Landed<'_> {
    /// How a refusal names it: `edits[0]`, `files[1] changes[2]`.
    fn name(&self) -> String {
        let planned = self.planned;
        let (part, single) = match &planned.item {
            Item::Lines { .. } => (planned.multi_items.then(|| format!("changes[{}]", self.index)), "the change"),
            Item::Block { symbol, .. } => (Some(format!("block `{symbol}`")), ""),
            Item::Pairs(_) => (planned.multi_items.then(|| format!("edits[{}]", self.index)), "the replacement"),
            _ => (None, "the diff"),
        };
        planned.name(part, single)
    }
}

/// A change that can't apply.
enum Missed<'e> {
    /// A numbered change: its paragraph, in the file's numbering.
    Line(String),
    /// A replacement, matched again against the file as it is.
    Pair {
        pair: &'e Pair,
        which: String,
        prefix: &'e str,
        failure: Failure,
    },
    Other(Failure),
}

enum Item<'e> {
    Pairs(&'e [Pair]),
    Lines { version: &'e str, changes: &'e [LineChange] },
    Block { version: &'e str, symbol: &'e str, line: Option<u32>, op: BlockOp, text: &'e str },
    Hunks { hunks: Vec<Hunk>, create: bool, rename_to: Option<String> },
    Delete,
    Move(String),
}

struct Planned<'e> {
    /// `files[1]: ` or empty.
    prefix: String,
    multi_items: bool,
    item: Item<'e>,
}

impl Planned<'_> {
    /// How a result names one of the entry's changes: `files[1] edits[0]`
    /// from the entry's prefix and `part`, else `single`.
    fn name(&self, part: Option<String>, single: &str) -> String {
        let entry = self.prefix.trim_end_matches(": ");
        match (entry.is_empty(), part) {
            (true, Some(part)) => part,
            (false, Some(part)) => format!("{entry} {part}"),
            (true, None) => single.to_owned(),
            (false, None) => entry.to_owned(),
        }
    }
}

struct Group<'e> {
    abs: PathBuf,
    key: PathBuf,
    display: String,
    items: Vec<Planned<'e>>,
}

/// `abs` as the filesystem spells it when they differ only in case
/// (Windows), so an edit keeps the file's own name.
fn real_case(abs: &Path) -> PathBuf {
    let key = util::canonical_key(abs);
    if key.exists() && util::slash(&key).eq_ignore_ascii_case(&util::slash(abs)) { key } else { abs.to_path_buf() }
}

fn same_key(a: &Path, b: &Path) -> bool {
    dove_os::paths::same_text_for(a, util::slash(a), util::slash(b))
}

/// Group the entries' changes by file, in the order files first appear.
fn plan<'e>(cx: &ToolCx, entries: &'e [Entry]) -> Result<Vec<Group<'e>>, Failure> {
    let mut groups: Vec<Group<'e>> = Vec::new();
    let add = |groups: &mut Vec<Group<'e>>, path: &str, planned: Planned<'e>| {
        let abs = real_case(&cx.resolve(path));
        let key = util::canonical_key(&abs);
        match groups.iter_mut().find(|group| same_key(&group.key, &key)) {
            Some(group) => group.items.push(planned),
            None => groups.push(Group { display: util::display_path(cx.cwd, &abs), abs, key, items: vec![planned] }),
        }
    };
    for entry in entries {
        let prefix = entry.prefix("");
        let path = entry.path.as_deref().unwrap_or_default();
        let planned = |item| Planned { prefix: prefix.clone(), multi_items: false, item };
        match &entry.kind {
            Kind::Replace(pairs) => add(&mut groups, path, Planned { multi_items: pairs.len() > 1, ..planned(Item::Pairs(pairs)) }),
            Kind::Lines { version, changes } => {
                add(&mut groups, path, Planned { multi_items: changes.len() > 1, ..planned(Item::Lines { version, changes }) })
            }
            Kind::Block { version, symbol, line, op, text } => {
                add(&mut groups, path, planned(Item::Block { version, symbol, line: *line, op: *op, text }))
            }
            Kind::Delete => add(&mut groups, path, planned(Item::Delete)),
            Kind::Move { to } => add(&mut groups, path, planned(Item::Move(to.clone()))),
            Kind::Diff(text) => {
                for file in udiff::parse(text, entry.path.as_deref()).map_err(|failure| failure.under(&prefix))? {
                    match (file.old_path, file.new_path) {
                        (None, Some(new)) => {
                            add(&mut groups, &new, planned(Item::Hunks { hunks: file.hunks, create: true, rename_to: None }))
                        }
                        (Some(old), None) => add(&mut groups, &old, planned(Item::Delete)),
                        (Some(old), Some(new)) => {
                            let renamed = !same_key(&cx.resolve(&old), &cx.resolve(&new));
                            add(
                                &mut groups,
                                &old,
                                planned(Item::Hunks { hunks: file.hunks, create: false, rename_to: renamed.then_some(new) }),
                            );
                        }
                        (None, None) => {
                            return Err(Failure::new(kind::ARGS, format!("{prefix}a diff from /dev/null to /dev/null changes nothing.")));
                        }
                    }
                }
            }
        }
    }
    Ok(groups)
}

/// One range of the version read: lines `start..end` (0-based, end
/// exclusive; `start == end` inserts) become `lines`.
struct Range {
    start: usize,
    end: usize,
    lines: Vec<String>,
    label: String,
}

fn shown(range: &Range) -> String {
    if range.start == range.end {
        format!("the gap before line {}", range.start + 1)
    } else {
        format!("lines {}", numbered::span(range.start as u32 + 1, range.end as u32))
    }
}

/// Rows `first..=last` of `lines` (clamped, capped) for a refusal.
fn rows(lines: &[&str], first: u32, last: u32) -> String {
    let total = lines.len() as u32;
    if total == 0 {
        return "(the file is empty)".into();
    }
    let first = first.clamp(1, total);
    let last = last.clamp(first, total);
    let mut set: BTreeSet<u32> = (first..=last).collect();
    if set.len() as u32 > REFUSAL_ROWS {
        let half = REFUSAL_ROWS / 2;
        set = (first..first + half).chain(last + 1 - half..=last).collect();
    }
    numbered::rows(lines, &set).0
}

fn same_line(a: &str, b: &str) -> bool {
    a.trim_end() == b.trim_end()
}

/// Checks of one numbered change against the file now (and the version the
/// agent saw, when this session kept it). `Err` is the paragraph a refusal
/// shows for it.
fn check_change(change: &LineChange, now: &[&str], seen: Option<&[&str]>, fresh: bool, label: &str) -> Result<Range, String> {
    let total = now.len() as u32;
    let insert = change.to + 1 == change.from;
    if (insert && change.from > total + 1) || (!insert && change.to > total) {
        return Err(format!(
            "{label}{} {} past the end: the file has {} lines.",
            if insert { "line" } else { "lines" },
            numbered::span(change.from, change.to.max(change.from)),
            numbered::thousands(total as usize)
        ));
    }
    let line = |n: u32| now.get(n as usize - 1).copied();
    // One line per `expect` entry, and two different ones only for a range
    // of two lines or more: anything else is a miscounted range.
    let multiline = change.expect.iter().enumerate().find_map(|(at, text)| {
        let count = text.trim_end_matches(['\r', '\n']).split('\n').count();
        (count > 1).then_some((at, count))
    });
    let two_for_one = !insert && change.from == change.to && change.expect.len() == 2 && !same_line(&change.expect[0], &change.expect[1]);
    if multiline.is_some() || two_for_one {
        let place = match (insert, change.from == change.to) {
            (true, _) => format!("insert before line {}", change.from),
            (false, true) => format!("line {}", change.from),
            (false, false) => format!("lines {}", numbered::span(change.from, change.to)),
        };
        let (problem, last) = match multiline {
            Some((at, count)) => (
                format!(
                    "`expect[{at}]` holds {count} lines, but `expect` is [{}] as you read them, one line each",
                    if insert { "line before, line after" } else { "first line, last line" }
                ),
                change.to.max(change.from),
            ),
            None => {
                let to = (change.from + 1..=total.min(change.from + REFUSAL_ROWS))
                    .find(|&n| line(n).is_some_and(|have| same_line(have, &change.expect[1])));
                let hint = to.map_or(String::new(), |to| format!(" (did you mean `to`: {to}?)"));
                (format!("`expect` has two different lines but the range is one line{hint}"), to.unwrap_or(change.from + 1))
            }
        };
        return Err(format!("{label}{place}: {problem}. The file there now:\n{}", rows(now, change.from.saturating_sub(1), last + 1)));
    }
    // The lines `expect` names, with what the agent expects of each.
    let expected: Vec<(u32, &str)> = if insert {
        let around = [change.from.checked_sub(1).filter(|&n| n >= 1), (change.from <= total).then_some(change.from)];
        around.into_iter().zip(change.expect.iter()).filter_map(|(n, text)| Some((n?, text.as_str()))).collect()
    } else {
        let mut pairs = vec![(change.from, change.expect[0].as_str())];
        // One line given for a longer range checks its first line only.
        if change.to != change.from && change.expect.len() == 2 {
            pairs.push((change.to, change.expect[1].as_str()));
        }
        pairs
    };
    let mut problems = Vec::new();
    for (n, want) in &expected {
        let have = line(*n).unwrap_or("");
        if !same_line(have, want) {
            let mut problem = format!("line {n} is {}, not {}", quote(have), quote(want));
            let elsewhere: Vec<usize> = now.iter().enumerate().filter(|(_, text)| same_line(text, want)).map(|(at, _)| at + 1).collect();
            if let [at] = elsewhere.as_slice() {
                problem.push_str(&format!(" (that text is on line {at} now)"));
            }
            problems.push(problem);
        }
    }
    // Every line the change replaces (or the two around a gap) as the
    // agent saw it in its version.
    if problems.is_empty()
        && let Some(seen) = seen
    {
        let checked: Vec<u32> = if insert {
            [change.from.checked_sub(1).filter(|&n| n >= 1), (change.from <= total).then_some(change.from)].into_iter().flatten().collect()
        } else {
            (change.from..=change.to).collect()
        };
        if let Some(n) = checked.iter().find(|&&n| seen.get(n as usize - 1).is_none_or(|was| !same_line(was, line(n).unwrap_or("")))) {
            problems.push(format!("line {n} changed since the version you read"));
        }
    }
    if insert && !fresh && change.expect.is_empty() && seen.is_none() {
        problems.push("this insert has no `expect` to check it by".into());
    }
    if !problems.is_empty() {
        return Err(format!(
            "{label}{}: {}. The file there now:\n{}",
            if insert {
                format!("insert before line {}", change.from)
            } else {
                format!("lines {}", numbered::span(change.from, change.to))
            },
            problems.join("; "),
            rows(now, change.from.saturating_sub(1), change.to.max(change.from) + 1)
        ));
    }
    Ok(Range { start: change.from as usize - 1, end: change.to as usize, lines: text_lines(&change.text), label: label.to_owned() })
}

/// The ranges a `block` change takes, or why it can't.
fn block_range(
    path: &Path,
    display: &str,
    now_text: &str,
    now: &[&str],
    seen_text: Option<&str>,
    fresh: bool,
    (version, current, symbol, line, op, text, label): (&str, &str, &str, Option<u32>, BlockOp, &str, &str),
) -> Result<Range, Failure> {
    let found = match block::find(path, now_text, now, symbol, line) {
        Lookup::One(found) => found,
        Lookup::None(names) => {
            let listed = if names.is_empty() {
                "dove finds no named blocks in it; use lines or replace".to_owned()
            } else {
                let more = names.len().saturating_sub(20);
                let mut shown = names.into_iter().take(20).collect::<Vec<_>>().join(", ");
                if more > 0 {
                    shown.push_str(&format!(", and {more} more"));
                }
                format!("its blocks: {shown}")
            };
            return Err(Failure::new(kind::NO_SYMBOL, format!("{label}no block named `{symbol}` in {display}; {listed}.")));
        }
        Lookup::Many(candidates) => {
            let listed: Vec<String> = candidates.iter().map(block::Block::describe).collect();
            return Err(Failure::new(
                kind::AMBIGUOUS_SYMBOL,
                format!(
                    "{label}`{symbol}` names {} blocks in {display}: {}. Name one with its container (`Type::name`), or add `line` with the line it starts on.",
                    candidates.len(),
                    listed.join(", ")
                ),
            ));
        }
    };
    if !fresh {
        let unchanged = seen_text.is_some_and(|seen_text| {
            let seen = util::split_lines(seen_text);
            match block::find(path, seen_text, &seen, symbol, line) {
                Lookup::One(was) => {
                    seen.get(was.docs as usize - 1..was.last as usize)
                        .map(|lines| lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>())
                        == now
                            .get(found.docs as usize - 1..found.last as usize)
                            .map(|lines| lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>())
                }
                _ => false,
            }
        });
        if !unchanged {
            let why = if seen_text.is_some() {
                "and the block changed with it"
            } else {
                "and this session didn't keep that version to compare the block with"
            };
            return Err(Failure::new(
                kind::STALE,
                format!(
                    "{label}{display} changed since {version} (it is {current} now), {why}. {} is now lines {}:\n{}\nSend the change again with version \"{current}\".",
                    found.describe(),
                    numbered::span(found.docs, found.last),
                    rows(now, found.docs, found.last)
                ),
            ));
        }
    }
    let lines = text_lines(text);
    let (first, docs, last) = (found.first as usize - 1, found.docs as usize - 1, found.last as usize);
    let range = match op {
        BlockOp::Replace => Range { start: first, end: last, lines, label: label.to_owned() },
        BlockOp::InsertBefore => Range { start: docs, end: docs, lines, label: label.to_owned() },
        BlockOp::InsertAfter => Range { start: last, end: last, lines, label: label.to_owned() },
        BlockOp::Delete => {
            // Take one blank line along when the block sat between blank
            // lines, or the blank line above it when it ended the file, so
            // no double gap or trailing gap is left.
            let blank = |at: usize| now.get(at).is_some_and(|line| line.trim().is_empty());
            let blank_before = docs > 0 && blank(docs - 1);
            let (start, end) = if (docs == 0 || blank_before) && blank(last) {
                (docs, last + 1)
            } else if blank_before && last == now.len() {
                (docs - 1, last)
            } else {
                (docs, last)
            };
            Range { start, end, lines: Vec::new(), label: label.to_owned() }
        }
    };
    Ok(range)
}

fn read_failure(error: &std::io::Error, display: &str) -> Failure {
    Failure::new(if error.kind() == std::io::ErrorKind::NotFound { kind::NOT_FOUND } else { kind::IO }, util::io_message(error, display))
}

/// Stage every file of a call; `Err` when any can't change, with every
/// reason and the files that would.
pub fn stage(cx: &ToolCx, entries: &[Entry]) -> Result<Vec<Staged>, Failure> {
    let groups = plan(cx, entries)?;
    let mut staged = Vec::with_capacity(groups.len());
    let mut ready = Vec::new();
    let mut missed = Vec::new();
    // Where moves go, to refuse two files landing on one path.
    let mut destinations: HashMap<String, String> = HashMap::new();
    for group in &groups {
        match stage_group(cx, group, &groups, &mut destinations) {
            Ok(file) => {
                ready.push(group);
                staged.push(file);
            }
            Err(failure) => missed.push(failure),
        }
    }
    let Some(mut failure) = joined(missed) else { return Ok(staged) };
    if !ready.is_empty() {
        let names: Vec<String> = ready
            .iter()
            .map(|group| {
                let mut names: Vec<&str> =
                    group.items.iter().map(|planned| planned.prefix.trim_end_matches(": ")).filter(|name| !name.is_empty()).collect();
                names.dedup();
                if names.is_empty() { group.display.clone() } else { format!("{} ({})", names.join(", "), group.display) }
            })
            .collect();
        let them = if names.len() == 1 { "it" } else { "them" };
        failure.message =
            format!("{} would apply; send {them} again unchanged, with these corrected:\n\n{}", listing(&names), failure.message);
    }
    Err(failure)
}

/// Several failures as one: the first's kind, every message.
fn joined(failures: impl IntoIterator<Item = Failure>) -> Option<Failure> {
    let mut failures = failures.into_iter();
    let mut first = failures.next()?;
    for other in failures {
        first.message.push_str("\n\n");
        first.message.push_str(&other.message);
    }
    Some(first)
}

/// `a`, `a and b`, `a, b and c`.
fn listing(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn stage_group(cx: &ToolCx, group: &Group, all: &[Group], destinations: &mut HashMap<String, String>) -> Result<Staged, Failure> {
    let Group { abs, key, display, items } = group;
    let first_prefix = items[0].prefix.clone();
    if abs.is_dir() {
        return Err(Failure::new(kind::ARGS, format!("{first_prefix}{display} is a folder; edit changes files.")));
    }
    let creating = items.iter().any(|planned| matches!(planned.item, Item::Hunks { create: true, .. }));
    if creating {
        if items.len() > 1 {
            return Err(Failure::new(
                kind::CONFLICT,
                format!("{first_prefix}{display} is created by a diff and changed again in the same call; send its whole text once."),
            ));
        }
        if std::fs::metadata(abs).is_ok_and(|meta| meta.len() > 0) {
            return Err(Failure::new(
                kind::EXISTS,
                format!(
                    "{first_prefix}the diff creates {display} (from /dev/null), but it exists; diff against its text, or replace it with write."
                ),
            ));
        }
        let Item::Hunks { hunks, .. } = &items[0].item else { unreachable!("checked above") };
        let mut text = hunks.iter().flat_map(udiff::added).collect::<Vec<_>>().join("\n");
        text.push('\n');
        return Ok(Staged {
            abs: abs.clone(),
            key: key.clone(),
            display: display.clone(),
            before: None,
            old_text: None,
            old_version: None,
            outcome: Outcome::Write { bytes: text.clone().into_bytes(), text },
            notes: Vec::new(),
        });
    }
    let bytes = util::read_bytes(abs).map_err(|error| {
        let failure = read_failure(&error, display);
        if failure.kind == kind::NOT_FOUND {
            Failure::new(
                kind::NOT_FOUND,
                format!("{first_prefix}{display} doesn't exist. edit changes existing files; create one with write."),
            )
        } else {
            failure.under(&first_prefix)
        }
    })?;
    let current = file_version(&bytes);
    let deletes = items.iter().filter(|planned| matches!(planned.item, Item::Delete)).count();
    let moves: Vec<(&str, &str)> = items
        .iter()
        .filter_map(|planned| match &planned.item {
            Item::Move(to) => Some((planned.prefix.as_str(), to.as_str())),
            Item::Hunks { rename_to: Some(to), .. } => Some((planned.prefix.as_str(), to.as_str())),
            _ => None,
        })
        .collect();
    if deletes > 0 && items.len() > 1 {
        return Err(Failure::new(
            kind::CONFLICT,
            format!("{first_prefix}{display} is deleted and changed in the same call; send one or the other."),
        ));
    }
    if moves.len() > 1 {
        return Err(Failure::new(kind::CONFLICT, format!("{first_prefix}{display} is moved twice in one call.")));
    }
    let base = |outcome, old_text| Staged {
        abs: abs.clone(),
        key: key.clone(),
        display: display.clone(),
        before: Some(bytes.clone()),
        old_text,
        old_version: Some(current.clone()),
        outcome,
        notes: Vec::new(),
    };
    if deletes == 1 {
        let old_text = String::from_utf8(bytes.clone()).ok().map(|raw| util::TextFile::decode(raw).text);
        return Ok(base(Outcome::Delete, old_text));
    }
    let edits_text = items.iter().any(|planned| !matches!(planned.item, Item::Move(_)));
    let file = match String::from_utf8(bytes.clone()) {
        Ok(raw) => Some(util::TextFile::decode(raw)),
        Err(error) if edits_text => {
            return Err(Failure::new(
                kind::NOT_TEXT,
                format!(
                    "{first_prefix}{display} is not UTF-8 text (first bad byte at offset {}); edit changes UTF-8 text only.",
                    error.utf8_error().valid_up_to()
                ),
            ));
        }
        Err(_) => None,
    };
    let original = file.as_ref().map(|file| file.text.clone());
    let mut notes = Vec::new();
    let mut text = original.clone().unwrap_or_default();
    // The texts the file went through before `text`, oldest first, to say
    // where the changes that apply go when others don't.
    let mut texts: Vec<String> = Vec::new();
    let mut landed: Vec<Landed> = Vec::new();
    let mut missed: Vec<Missed> = Vec::new();

    // Numbered and named changes, all against the version read.
    let now = util::split_lines(&text);
    let mut ranges: Vec<(Range, &Planned, usize)> = Vec::new();
    // The version cited when it isn't the file's, and whether this
    // session kept it.
    let mut stale_from: Option<String> = None;
    let mut seen_missing = false;
    for planned in items {
        match &planned.item {
            Item::Lines { version, changes } => {
                let fresh = *version == current;
                let kept = (!fresh).then(|| cx.snapshots.text_of(key, version)).flatten();
                let seen = kept.as_deref().map(util::split_lines);
                for (index, change) in changes.iter().enumerate() {
                    let label = if planned.multi_items { format!("{}changes[{index}]: ", planned.prefix) } else { planned.prefix.clone() };
                    match check_change(change, &now, seen.as_deref(), fresh, &label) {
                        Ok(range) => ranges.push((range, planned, index)),
                        Err(paragraph) => missed.push(Missed::Line(paragraph)),
                    }
                }
                if !fresh {
                    stale_from = Some((*version).to_owned());
                    seen_missing |= kept.is_none();
                }
            }
            Item::Block { version, symbol, line, op, text: new } => {
                let fresh = *version == current;
                let kept = (!fresh).then(|| cx.snapshots.text_of(key, version)).flatten();
                if !fresh {
                    stale_from = Some((*version).to_owned());
                }
                match block_range(
                    abs,
                    display,
                    &text,
                    &now,
                    kept.as_deref(),
                    fresh,
                    (*version, current.as_str(), *symbol, *line, *op, *new, planned.prefix.as_str()),
                ) {
                    Ok(range) => ranges.push((range, planned, 0)),
                    Err(failure) => missed.push(Missed::Other(failure)),
                }
            }
            _ => {}
        }
    }
    if !ranges.is_empty() {
        ranges.sort_by_key(|(range, ..)| (range.start, range.end));
        for pair in ranges.windows(2) {
            let (first, second) = (&pair[0].0, &pair[1].0);
            if second.start < first.end {
                return Err(Failure::new(
                    kind::OVERLAP,
                    format!(
                        "{}{} and {}{} in {display} overlap; merge them into one change.",
                        first.label,
                        shown(first),
                        second.label,
                        shown(second)
                    ),
                ));
            }
        }
        let ends_with_newline = text.ends_with('\n') || text.is_empty();
        let mut out: Vec<String> = Vec::with_capacity(now.len() + 8);
        let mut cursor = 0usize;
        for (range, ..) in &ranges {
            out.extend(now[cursor..range.start].iter().map(|line| (*line).to_owned()));
            out.extend(range.lines.iter().cloned());
            cursor = range.end;
        }
        out.extend(now[cursor..].iter().map(|line| (*line).to_owned()));
        let mut result = out.join("\n");
        if ends_with_newline && !out.is_empty() {
            result.push('\n');
        }
        texts.push(std::mem::replace(&mut text, result));
        landed.extend(ranges.into_iter().map(|(range, planned, index)| Landed {
            planned,
            index,
            span: Some((range.start as u32 + 1, range.end as u32)),
            before: 0,
        }));
        if let Some(old) = &stale_from {
            notes.push(if seen_missing {
                format!("Applied to a newer version: the file changed since {old}, and the lines you named still hold what `expect` says.")
            } else {
                format!("Applied to a newer version: the file changed since {old}, but not in the lines you changed.")
            });
        }
    }

    // Text changes, in order, on the result.
    for planned in items {
        match &planned.item {
            Item::Pairs(pairs) => {
                for (index, pair) in pairs.iter().enumerate() {
                    let which = if planned.multi_items { format!("edits[{index}]: ") } else { String::new() };
                    match replace::apply(&text, pair, &which, display) {
                        Ok((next, note)) => {
                            notes.extend(note);
                            texts.push(std::mem::replace(&mut text, next));
                            landed.push(Landed { planned, index, span: None, before: texts.len() - 1 });
                        }
                        Err(failure) => {
                            missed.push(Missed::Pair { pair, failure: failure.under(&planned.prefix), which, prefix: &planned.prefix })
                        }
                    }
                }
            }
            Item::Hunks { hunks, .. } => match udiff::apply(&text, hunks, display) {
                Ok((next, loosely)) => {
                    if loosely {
                        notes.push("Some diff context matched only with whitespace ignored; check the result.".into());
                    }
                    texts.push(std::mem::replace(&mut text, next));
                    landed.push(Landed { planned, index: 0, span: None, before: texts.len() - 1 });
                }
                Err(failure) => missed.push(Missed::Other(failure.under(&planned.prefix))),
            },
            _ => {}
        }
    }
    // Any change that can't apply refuses the file as it is, naming the
    // ones that would.
    if !missed.is_empty() {
        let would = would_apply(&landed, &texts, &text);
        return Err(refused(
            missed,
            &would,
            texts.first().map(String::as_str),
            (display, &current, stale_from.as_deref()),
            first_prefix.is_empty(),
        ));
    }

    let new_bytes = match &file {
        Some(file) => file.persist(&text).into_bytes(),
        None => bytes.clone(),
    };
    let mut staged = base(Outcome::Delete, original.clone());
    staged.notes = notes;
    staged.outcome = match moves.first() {
        Some((prefix, to)) => {
            let dest = real_case(&cx.resolve(to));
            let dest_key = util::canonical_key(&dest);
            let dest_display = util::display_path(cx.cwd, &dest);
            let renaming_case = same_key(&dest_key, key);
            if !renaming_case && std::fs::symlink_metadata(&dest).is_ok() {
                return Err(Failure::new(
                    kind::EXISTS,
                    format!("{prefix}{dest_display} exists; a move never replaces a file. Pick another name, or delete it first."),
                ));
            }
            if all.iter().any(|other| same_key(&other.key, &dest_key) && !same_key(&other.key, key)) {
                return Err(Failure::new(
                    kind::CONFLICT,
                    format!("{prefix}{dest_display} is changed in this call and also the target of a move."),
                ));
            }
            let folded = util::slash(&dest_key).to_lowercase();
            if let Some(other) = destinations.insert(folded, display.clone()) {
                return Err(Failure::new(kind::CONFLICT, format!("{prefix}{other} and {display} are both moved to {dest_display}.")));
            }
            let text = file.is_some().then_some(text);
            Outcome::Move { abs: dest, key: dest_key, display: dest_display, text, bytes: new_bytes }
        }
        None => {
            if Some(&text) == original.as_ref() {
                return Err(Failure::new(
                    kind::NO_CHANGE,
                    format!("{first_prefix}the edit leaves {display} as it is ({current}); nothing to write."),
                ));
            }
            Outcome::Write { text, bytes: new_bytes }
        }
    };
    Ok(staged)
}

/// Why a file's changes can't all apply, as one failure, after the ones
/// that would (`would`, see [`would_apply`]). The file is as it was, so a
/// replacement that failed after others applied is matched again against
/// it (`original`, set when any did) for messages in its numbering. `lead`
/// says nothing was written (a single-file call; a `files` call says so
/// for every file).
fn refused(
    missed: Vec<Missed>,
    would: &[String],
    original: Option<&str>,
    (display, current, stale_from): (&str, &str, Option<&str>),
    lead: bool,
) -> Failure {
    let mut paragraphs = Vec::new();
    let mut others = Vec::new();
    for missed in missed {
        match missed {
            Missed::Line(paragraph) => paragraphs.push(paragraph),
            Missed::Pair { pair, which, prefix, failure } => {
                others.push(match original.map(|original| replace::apply(original, pair, &which, display)) {
                    Some(Err(again)) => again.under(prefix),
                    _ => failure,
                })
            }
            Missed::Other(failure) => others.push(failure),
        }
    }
    let lines = (!paragraphs.is_empty()).then(|| {
        let (failure_kind, opening) = match stale_from {
            Some(old) => {
                (kind::STALE, format!("{display} changed since {old} (it is {current} now), and lines you change changed with it."))
            }
            None => (kind::EXPECT_MISMATCH, format!("{display} doesn't hold the lines this edit expects.")),
        };
        Failure::new(
            failure_kind,
            format!(
                "{opening}\n\n{}\n\nSend the change again with version \"{current}\" and the line numbers and text shown above.",
                paragraphs.join("\n\n")
            ),
        )
    });
    let mut failure = joined(lines.into_iter().chain(others))
        .unwrap_or_else(|| Failure::new(kind::NO_CHANGE, format!("Nothing in the edit applies to {display}.")));
    if !would.is_empty() {
        let lead = if lead { "Nothing was written. " } else { "" };
        let them = if would.len() == 1 { "it" } else { "them" };
        failure.message = format!(
            "{lead}{} would apply to {display}; send {them} again unchanged, with these corrected:\n\n{}",
            listing(would),
            failure.message
        );
    }
    failure
}

/// The changes that would apply, named with their lines in the file as it
/// is (`texts` the file went through, then `text`).
fn would_apply(landed: &[Landed], texts: &[String], text: &str) -> Vec<String> {
    let original = texts.first().map_or(text, String::as_str);
    landed
        .iter()
        .map(|done| {
            let span = done.span.unwrap_or_else(|| {
                let before = texts[done.before].as_str();
                let after = texts.get(done.before + 1).map_or(text, String::as_str);
                // Its lines in the text it applied to, then in the file's.
                let span = hull(&render::changed(after, before));
                if done.before == 0 || span.0 == 0 { span } else { carried(&diff::old_to_new(before, original), span) }
            });
            let name = done.name();
            match span {
                (0, _) => name,
                (first, last) if last < first => format!("{name} (before line {})", numbered::thousands(first as usize)),
                (first, last) if first == last => format!("{name} (line {})", numbered::thousands(first as usize)),
                (first, last) => format!("{name} (lines {})", numbered::span(first, last)),
            }
        })
        .collect()
}

/// The first and last of `spans`; `(0, 0)` for none.
fn hull(spans: &[(u32, u32)]) -> (u32, u32) {
    match (spans.first(), spans.last()) {
        (Some(first), Some(last)) => (first.0, last.1),
        _ => (0, 0),
    }
}

/// `span` of one text in another that `map` (line → line) leads to; lines
/// an earlier change wrote keep their numbers.
fn carried(map: &[Option<u32>], (first, last): (u32, u32)) -> (u32, u32) {
    let moved = |n: u32| n.checked_sub(1).and_then(|index| map.get(index as usize).copied().flatten());
    let new_first = (first..=last).find_map(moved).unwrap_or(first);
    let new_last = (first..=last).rev().find_map(moved).unwrap_or(new_first);
    (new_first, new_last.max(new_first))
}
