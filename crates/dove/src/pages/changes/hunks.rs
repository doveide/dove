//! A file's change as the Changes view draws it: hunks with two lines of
//! context, each headed by the code it is in ("@@ impl GutterWatcher ·
//! lines 36–52"), and what Keep, Undo, Stage or Unstage of one hunk or one
//! line acts on. Pure: the view computes it off the UI thread from the two
//! texts and draws it.

use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_diff::{Diff, DiffOptions, Picks, RowKind, Side};

use crate::changes::Part;

/// Unchanged lines shown above and below each change.
pub const CONTEXT: usize = 2;
/// Hunks shown before "N more hunks".
pub const SHOWN: usize = 3;
/// Changed lines past which a file waits to be asked for ("Too big to
/// show").
pub const TOO_BIG: usize = 3000;

/// One hunk of a file's change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// Its rows in the unified view ([`Diff::row`]).
    pub rows: Range<usize>,
    /// Its rows side by side ([`Diff::side_row`]).
    pub side_rows: Range<usize>,
    /// Its changed blocks ([`Diff::blocks`]).
    pub blocks: Range<usize>,
    /// The lines it changes: what acting on the whole hunk acts on.
    pub part: Part,
    /// The code it is in ("impl GutterWatcher", "fn on_save").
    pub scope: Option<String>,
    /// The lines it shows, 1-based and inclusive: of the new text, of the
    /// old one for a deleted file.
    pub lines: (usize, usize),
    /// It only adds lines.
    pub new: bool,
}

impl Hunk {
    /// The header's words: "@@ fn on_save · lines 53–60 · new".
    pub fn header(&self) -> String {
        let mut text = String::from("@@ ");
        if let Some(scope) = &self.scope {
            text.push_str(scope);
            text.push_str(" · ");
        }
        if self.lines.0 == self.lines.1 {
            text.push_str(&format!("line {}", self.lines.0));
        } else {
            text.push_str(&format!("lines {}–{}", self.lines.0, self.lines.1));
        }
        if self.new {
            text.push_str(" · new");
        }
        text
    }
}

/// A file's two texts, their diff and its hunks.
pub struct FileDiff {
    pub old: Arc<str>,
    pub new: Arc<str>,
    pub diff: Diff,
    pub hunks: Vec<Hunk>,
    /// Lines added and removed.
    pub added: usize,
    pub removed: usize,
}

impl FileDiff {
    pub fn new(old: Arc<str>, new: Arc<str>) -> Self {
        const DIFF_DEADLINE: Duration = Duration::from_millis(500);
        const UNPAIRED_THRESHOLD: usize = 4 * 1024 * 1024;
        let options = DiffOptions { deadline: Some(Instant::now() + DIFF_DEADLINE), ..DiffOptions::default() };
        let diff = if old.len() + new.len() > UNPAIRED_THRESHOLD {
            Diff::new_unpaired(&old, &new, &options)
        } else {
            Diff::new(&old, &new, &options)
        };
        let hunks = hunks(&diff, &old, &new);
        let summary = diff.summary();
        Self { added: summary.added, removed: summary.removed, old, new, diff, hunks }
    }

    /// The text of `line` of `side`.
    pub fn line(&self, side: Side, line: usize) -> &str {
        let text = match side {
            Side::Old => &self.old,
            Side::New => &self.new,
        };
        self.diff.lines(side).line(text, line)
    }

    /// Its byte range in that side's text.
    pub fn range(&self, side: Side, line: usize) -> Range<usize> {
        self.diff.lines(side).range(line)
    }

    /// Too many changed lines to draw at once.
    pub fn too_big(&self) -> bool {
        self.added + self.removed > TOO_BIG
    }

    /// The old text with the changed rows `rows` (unified rows of the diff)
    /// taken: what the old side becomes when some lines are kept.
    pub fn with_rows(&self, rows: Range<usize>) -> String {
        let mut picks = Picks::none();
        for row in rows {
            let at = self.diff.row(row);
            if at.kind != RowKind::Context && at.block.is_some() {
                picks.set_row(row, Side::New);
            }
        }
        self.diff.compose(&self.old, &self.new, &picks)
    }

    /// The changed lines among the unified rows `rows`, as a [`Part`].
    pub fn part_of_rows(&self, rows: Range<usize>) -> Option<Part> {
        let mut old: Option<Range<usize>> = None;
        let mut new: Option<Range<usize>> = None;
        let grow = |range: &mut Option<Range<usize>>, line: usize| {
            *range = Some(match range.take() {
                Some(range) => range.start.min(line)..range.end.max(line + 1),
                None => line..line + 1,
            });
        };
        for row in rows {
            let at = self.diff.row(row);
            match at.kind {
                RowKind::Removed => grow(&mut old, at.old?),
                RowKind::Added => grow(&mut new, at.new?),
                RowKind::Context => {}
            }
        }
        if old.is_none() && new.is_none() {
            return None;
        }
        // An empty side sits where the other side's change is.
        let empty_at = |side: Side, other: &Range<usize>, other_side: Side| {
            let row = self.diff.row_of(other_side, other.start);
            let at = self.diff.row(row);
            let line = match side {
                Side::Old => at.old,
                Side::New => at.new,
            };
            line.unwrap_or_else(|| self.diff.blocks()[at.block.unwrap_or(0)].range_start(side))
        };
        let old_range = match (&old, &new) {
            (Some(old), _) => old.clone(),
            (None, Some(new)) => {
                let at = empty_at(Side::Old, new, Side::New);
                at..at
            }
            (None, None) => unreachable!(),
        };
        let new_range = match (&new, &old) {
            (Some(new), _) => new.clone(),
            (None, Some(old)) => {
                let at = empty_at(Side::New, old, Side::Old);
                at..at
            }
            (None, None) => unreachable!(),
        };
        Some(Part { old: old_range, new: new_range })
    }

    /// The hunk and the row (unified, or side by side when `split`) that
    /// show `line` (1-based, of the new text): the row of that line when a
    /// hunk shows it, else the first row of the next hunk below it (the
    /// last hunk when it is past them all). `None` when nothing changed.
    pub fn row_of_line(&self, line: usize, split: bool) -> Option<(usize, usize)> {
        let wanted = line.checked_sub(1)?;
        let new_of = |row: usize| if split { self.diff.side_row(row).new } else { self.diff.row(row).new };
        let rows_of = |hunk: &Hunk| if split { hunk.side_rows.clone() } else { hunk.rows.clone() };
        for (number, hunk) in self.hunks.iter().enumerate() {
            let rows = rows_of(hunk);
            if let Some(row) = rows.clone().find(|&row| new_of(row) == Some(wanted)) {
                return Some((number, row));
            }
            if rows.clone().any(|row| new_of(row).is_some_and(|new| new > wanted)) {
                return Some((number, rows.start));
            }
        }
        let last = self.hunks.len().checked_sub(1)?;
        Some((last, rows_of(&self.hunks[last]).start))
    }
}

/// Where a block's lines of `side` start, for an empty side.
trait BlockStart {
    fn range_start(&self, side: Side) -> usize;
}

impl BlockStart for dove_diff::Block {
    fn range_start(&self, side: Side) -> usize {
        match side {
            Side::Old => self.old.start,
            Side::New => self.new.start,
        }
    }
}

/// The hunks of `diff` (of `old` to `new`) with [`CONTEXT`] lines around.
pub fn hunks(diff: &Diff, old: &str, new: &str) -> Vec<Hunk> {
    // The code a hunk is in is read from the side that has it.
    let (text, side) = if new.is_empty() { (old, Side::Old) } else { (new, Side::New) };
    let raw_hunks = diff.hunks(CONTEXT);
    if raw_hunks.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let changed_ranges: Vec<Range<usize>> = raw_hunks
        .iter()
        .map(|hunk| {
            let blocks = &diff.blocks()[hunk.blocks.clone()];
            let first = &blocks[0];
            let last = &blocks[blocks.len() - 1];
            match side {
                Side::Old => first.old.start..last.old.end,
                Side::New => first.new.start..last.new.end,
            }
        })
        .collect();
    let scopes = scopes_for_hunks(&lines, &changed_ranges);
    raw_hunks
        .into_iter()
        .zip(scopes)
        .map(|(hunk, scope)| {
            let blocks = &diff.blocks()[hunk.blocks.clone()];
            let first = &blocks[0];
            let last = &blocks[blocks.len() - 1];
            let part = Part { old: first.old.start..last.old.end, new: first.new.start..last.new.end };
            let shown = match side {
                Side::Old => hunk.old.clone(),
                Side::New => hunk.new.clone(),
            };
            let lines = (shown.start + 1, shown.end.max(shown.start + 1));
            Hunk {
                rows: hunk.rows,
                side_rows: hunk.side_rows,
                new: blocks.iter().all(|block| block.old.is_empty()),
                blocks: hunk.blocks,
                part,
                scope,
                lines,
            }
        })
        .collect()
}

/// Active declaration tracked during the single forward pass in [`scopes_for_hunks`].
struct ActiveScope {
    at: usize,
    name: String,
    kind: ScopeKind,
}

enum ScopeKind {
    Heading(usize),
    Indent(usize),
    Braces { open_line: usize, open: usize },
    FixedEnd(usize),
}

/// Compute [`scope_of`] for every monotonically-ordered hunk in one O(N) forward pass
/// over `lines`, avoiding O(H * N^2) rescans on files with many hunks.
fn scopes_for_hunks(lines: &[&str], changed_ranges: &[Range<usize>]) -> Vec<Option<String>> {
    const SIGNATURE: usize = 16;
    let mut results = vec![None; changed_ranges.len()];
    let mut queries: Vec<(usize, usize, usize)> = Vec::new();
    for (idx, changed) in changed_ranges.iter().enumerate() {
        let first = changed.clone().find(|&at| lines.get(at).is_some_and(|line| !line.trim().is_empty())).unwrap_or(changed.start);
        if first < changed.end
            && let Some(name) = lines.get(first).and_then(|line| declaration(line))
        {
            results[idx] = Some(name);
            continue;
        }
        if changed.start > 0 && first < lines.len() {
            queries.push((first, changed.start, idx));
        }
    }
    if queries.is_empty() {
        return results;
    }
    queries.sort_by_key(|&(first, _, _)| first);
    let max_first = queries.last().map_or(0, |&(first, _, _)| first);
    let scan_len = max_first.saturating_add(1).min(lines.len());
    let mut active: Vec<ActiveScope> = Vec::new();
    let mut next_q = 0usize;

    for (line_ix, &line) in lines.iter().enumerate().take(scan_len) {
        // Close headings, indent blocks, and fixed-end scopes that ended on or before `line_ix`.
        let trimmed = line.trim();
        let line_heading = heading_level(line);
        let line_indent = if !trimmed.is_empty() { Some(indent(line)) } else { None };
        active.retain(|scope| match scope.kind {
            ScopeKind::Heading(level) => line_heading.is_none_or(|other| other > level),
            ScopeKind::Indent(depth) => line_indent.is_none_or(|d| d > depth),
            ScopeKind::FixedEnd(end_exclusive) => line_ix < end_exclusive,
            ScopeKind::Braces { .. } => true,
        });

        // Answer any queries whose `first` is `line_ix` (before braces on `line_ix` close,
        // because `extent` returns `next + 1 > line_ix` for a brace closing on `line_ix`).
        while next_q < queries.len() && queries[next_q].0 == line_ix {
            let (_, changed_start, idx) = queries[next_q];
            results[idx] = active.iter().rev().find(|scope| scope.at < changed_start).map(|scope| scope.name.clone());
            next_q += 1;
        }
        if next_q >= queries.len() {
            break;
        }

        // Update active brace-delimited scopes whose opening `{` was on an earlier line.
        if active.iter().any(|s| matches!(s.kind, ScopeKind::Braces { open_line, .. } if line_ix > open_line)) {
            let mut has_braces = false;
            for b in line.as_bytes() {
                if *b == b'{' || *b == b'}' {
                    has_braces = true;
                    break;
                }
            }
            if has_braces {
                for scope in &mut active {
                    if let ScopeKind::Braces { open_line, open } = &mut scope.kind
                        && line_ix > *open_line
                    {
                        for &b in line.as_bytes() {
                            if b == b'{' {
                                *open += 1;
                            } else if b == b'}' {
                                *open = open.saturating_sub(1);
                            }
                        }
                    }
                }
                active.retain(|scope| !matches!(scope.kind, ScopeKind::Braces { open: 0, .. }));
            }
        }

        // Check if `line_ix` itself opens a new declaration that could enclose later lines.
        if let Some(name) = declaration(line) {
            if let Some(level) = line_heading {
                active.push(ActiveScope { at: line_ix, name, kind: ScopeKind::Heading(level) });
            } else if line.trim_end().ends_with(':') && !line.contains('{') {
                active.push(ActiveScope { at: line_ix, name, kind: ScopeKind::Indent(indent(line)) });
            } else {
                let depth = indent(line);
                let mut open = 0usize;
                let mut opened = false;
                let end_scan = (line_ix + SIGNATURE + 1).min(lines.len());
                let mut kind = None;
                for (next, text) in lines.iter().enumerate().take(end_scan).skip(line_ix) {
                    for &b in text.as_bytes() {
                        if b == b'{' {
                            open += 1;
                            opened = true;
                        } else if b == b'}' {
                            open = open.saturating_sub(1);
                        }
                    }
                    if opened {
                        if open == 0 {
                            if next > line_ix {
                                kind = Some(ScopeKind::FixedEnd(next + 1));
                            }
                        } else {
                            kind = Some(ScopeKind::Braces { open_line: next, open });
                        }
                        break;
                    }
                    let t = text.trim();
                    if t.ends_with(';') || (next > line_ix && indent(text) == depth && t.starts_with("end")) {
                        if next > line_ix {
                            kind = Some(ScopeKind::FixedEnd(next + 1));
                        }
                        break;
                    }
                }
                if let Some(kind) = kind {
                    active.push(ActiveScope { at: line_ix, name, kind });
                }
            }
        }
    }

    results
}

/// The code the change `changed` (lines of `lines`; empty where lines were
/// only removed) is in, as git's funcname names a hunk but read from the
/// change rather than from the context above it: the declaration the change
/// starts with, else the nearest declaration above it that still spans it.
#[cfg(test)]
pub fn scope_of(lines: &[&str], changed: Range<usize>) -> Option<String> {
    // Blank lines the change starts with don't count.
    let first = changed.clone().find(|&at| lines.get(at).is_some_and(|line| !line.trim().is_empty())).unwrap_or(changed.start);
    if first < changed.end
        && let Some(name) = lines.get(first).and_then(|line| declaration(line))
    {
        return Some(name);
    }
    (0..changed.start.min(lines.len())).rev().find_map(|at| {
        let name = declaration(lines[at])?;
        (extent(lines, at) > first).then_some(name)
    })
}

/// Leading whitespace, a tab counted as four.
fn indent(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

/// Where the declaration on line `at` ends (exclusive): the line its braces
/// close on, the next line indented no deeper for a block opened by `:`
/// (Python), the `end` at its depth (Ruby, Lua), the next heading as deep or
/// deeper for a Markdown heading, else just its own line (`mod name;`).
#[cfg(test)]
fn extent(lines: &[&str], at: usize) -> usize {
    /// Lines a signature may run over before its body opens.
    const SIGNATURE: usize = 16;
    let line = lines[at];
    if let Some(level) = heading_level(line) {
        return (at + 1..lines.len()).find(|&next| heading_level(lines[next]).is_some_and(|other| other <= level)).unwrap_or(lines.len());
    }
    let depth = indent(line);
    if line.trim_end().ends_with(':') && !line.contains('{') {
        return (at + 1..lines.len()).find(|&next| !lines[next].trim().is_empty() && indent(lines[next]) <= depth).unwrap_or(lines.len());
    }
    let mut open = 0usize;
    let mut opened = false;
    for (next, text) in lines.iter().enumerate().skip(at) {
        for c in text.chars() {
            match c {
                '{' => {
                    open += 1;
                    opened = true;
                }
                '}' => open = open.saturating_sub(1),
                _ => {}
            }
        }
        if opened && open == 0 {
            return next + 1;
        }
        if !opened {
            let trimmed = text.trim();
            if trimmed.ends_with(';') || (next > at && indent(text) == depth && trimmed.starts_with("end")) {
                return next + 1;
            }
            if next - at >= SIGNATURE {
                break;
            }
        }
    }
    if opened { lines.len() } else { at + 1 }
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    (hashes > 0 && hashes <= 6 && line[hashes..].starts_with(' ')).then_some(hashes)
}

/// What `line` declares, as a hunk header names it ("impl GutterWatcher",
/// "fn on_save", "class Pane", "## Building"); `None` when it declares
/// nothing.
pub fn declaration(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if heading_level(trimmed).is_some() && !line.starts_with(' ') {
        return Some(trimmed.chars().take(48).collect());
    }
    const MODIFIERS: &[&str] = &[
        "pub",
        "async",
        "unsafe",
        "const",
        "export",
        "default",
        "static",
        "public",
        "private",
        "protected",
        "abstract",
        "final",
        "extern",
        "override",
        "virtual",
    ];
    const KEYWORDS: &[&str] = &[
        "fn",
        "impl",
        "struct",
        "enum",
        "trait",
        "mod",
        "union",
        "class",
        "def",
        "function",
        "interface",
        "func",
        "type",
        "namespace",
        "macro_rules!",
    ];
    let mut rest = trimmed;
    loop {
        let word_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        let word = &rest[..word_end];
        // `pub(crate)`, `extern "C"`.
        let bare = word.split('(').next().unwrap_or(word);
        if MODIFIERS.contains(&bare) || word.starts_with('"') {
            rest = rest[word_end..].trim_start();
            continue;
        }
        // `impl<T>` is `impl` with its generics.
        if !KEYWORDS.contains(&word.split('<').next().unwrap_or(word)) {
            return None;
        }
        let name_part = rest[word_end..].trim_start();
        let name_end = name_part.find(['(', '{', ':', ';', '=']).unwrap_or(name_part.len());
        let name = name_part[..name_end].split(" where").next().unwrap_or_default().trim();
        // `type` alone is too common a word outside declarations.
        if name.is_empty() || (word == "type" && !name.chars().next().is_some_and(char::is_uppercase)) {
            return None;
        }
        let name = if word == "fn" || word == "def" || word == "func" || word == "function" {
            name.split('<').next().unwrap_or(name).trim()
        } else {
            name
        };
        return Some(format!("{word} {name}").chars().take(48).collect());
    }
}

/// How many hunks to draw: [`SHOWN`] until the rest are asked for.
pub fn shown(total: usize, expanded: bool) -> usize {
    if expanded { total } else { total.min(SHOWN) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const BEFORE: &str = "\
pub struct GutterWatcher {
    debounce: Duration,
}

impl GutterWatcher {
    pub fn spawn(settings: &Settings, cx: &mut App) -> Self {
        let debounce = Duration::from_millis(150);
        let task = cx.spawn(async move |cx| {
            loop {
                edits.settled(debounce).await;
            }
        });
        Self { debounce, task }
    }

    fn refresh(&mut self, cx: &mut App) {
        let now = Instant::now();
        let since = now - self.last;
        self.last = now;
        log::trace!(\"refresh after {since:?}\");
        self.timer.restart(150, cx);
    }
}
";

    fn after() -> String {
        BEFORE
            .replace(
                "        let debounce = Duration::from_millis(150);\n",
                "        let debounce = settings.gutter.debounce();\n        if settings.gutter.on_save_only {\n            return Self::on_save(cx);\n        }\n",
            )
            .replace(
                "    fn refresh(",
                "    fn on_save(cx: &mut App) -> Self {\n        Self { debounce: Duration::ZERO, task }\n    }\n\n    fn refresh(",
            )
            .replace("restart(150, cx)", "restart(self.debounce, cx)")
    }

    #[test]
    fn hunks_are_named_after_the_code_they_are_in() {
        let file = FileDiff::new(BEFORE.into(), after().into());
        let headers: Vec<String> = file.hunks.iter().map(Hunk::header).collect();
        assert_eq!(
            headers,
            ["@@ fn spawn · lines 5–12", "@@ fn on_save · lines 17–24 · new", "@@ fn refresh · lines 26–30"],
            "a hunk takes the code its first change is in, with the lines the hunk shows"
        );
        assert_eq!((file.added, file.removed), (9, 2));
    }

    #[test]
    fn a_hunk_that_adds_a_declaration_is_named_after_it() {
        // The context above shows a one-line fn; the hunk adds `on_save`.
        let old = "impl W {\n    fn a(&self) -> u8 { 1 }\n\n    fn b(&self) {\n        go();\n    }\n}\n";
        let new = "impl W {\n    fn a(&self) -> u8 { 1 }\n\n    fn on_save() {\n        save();\n    }\n\n    fn b(&self) {\n        go();\n    }\n}\n";
        let file = FileDiff::new(old.into(), new.into());
        assert_eq!(file.hunks[0].header(), "@@ fn on_save · lines 2–9 · new");
    }

    #[test]
    fn a_hunk_is_named_by_where_its_change_starts_not_by_its_context() {
        // A change above every declaration: the `fn main` its context shows
        // below doesn't contain it.
        let old = "use std::io;\n\nfn main() {\n    let a = 1;\n    run(a);\n}\n";
        let file = FileDiff::new(old.into(), old.replace("std::io", "std::fs").into());
        assert_eq!(file.hunks[0].header(), "@@ lines 1–3");
        // A change at the end of `a` whose context runs into `b`: `a`.
        let old = "fn a() {\n    one();\n    two();\n}\nfn b() {\n    three();\n}\n";
        let file = FileDiff::new(old.into(), old.replace("two", "TWO").into());
        assert_eq!(file.hunks[0].header(), "@@ fn a · lines 1–5");
        // A signature over several lines, a Python def, a deleted line.
        let old = "impl W {\n    pub fn spawn(\n        a: u8,\n    ) -> Self {\n        go(a);\n        stop();\n    }\n}\n";
        let file = FileDiff::new(old.into(), old.replace("go(a)", "go(a + 1)").into());
        assert_eq!(file.hunks[0].header(), "@@ fn spawn · lines 3–7");
        let file = FileDiff::new(old.into(), old.replace("        stop();\n", "").into());
        assert_eq!(file.hunks[0].header(), "@@ fn spawn · lines 4–7");
        let old = "class Pane:\n    def draw(self):\n        a = 1\n        b = 2\n\n    def hide(self):\n        pass\n";
        let file = FileDiff::new(old.into(), old.replace("b = 2", "b = 3").into());
        assert_eq!(file.hunks[0].header(), "@@ def draw · lines 2–6");
    }

    #[test]
    fn keeping_a_hunk_takes_only_its_lines() {
        let file = FileDiff::new(BEFORE.into(), after().into());
        let first = &file.hunks[0];
        // Keep hunk applies its part: the first hunk's lines only.
        assert_eq!(first.part.old, 6..7);
        assert_eq!(first.part.new, 6..10);
        assert!(file.hunks[1..].iter().all(|hunk| hunk.part.new.start >= first.part.new.end), "later hunks stay out of it");
    }

    #[test]
    fn some_rows_make_a_part_of_their_changed_lines() {
        let file = FileDiff::new(BEFORE.into(), after().into());
        let rows = file.hunks[0].rows.clone();
        // Every row of the first hunk: its removed line and four added ones.
        assert_eq!(file.part_of_rows(rows.clone()), Some(file.hunks[0].part.clone()));
        // One added row alone: an empty old side at its place.
        let added = rows.clone().find(|&row| file.diff.row(row).kind == RowKind::Added).unwrap();
        let part = file.part_of_rows(added..added + 1).unwrap();
        assert_eq!(part.new, 6..7);
        assert!(part.old.is_empty());
        // Context alone is nothing.
        assert_eq!(file.part_of_rows(rows.start..rows.start + 1), None);
        let kept = file.with_rows(added..added + 1);
        assert!(kept.contains("Duration::from_millis(150)") && kept.contains("settings.gutter.debounce()"));
    }

    #[test]
    fn declarations_are_read_across_languages() {
        assert_eq!(declaration("    pub(crate) async fn spawn<T>(x: T) {").as_deref(), Some("fn spawn"));
        assert_eq!(declaration("impl<T> Drop for Guard<T> {").as_deref(), Some("impl<T> Drop for Guard<T>"));
        assert_eq!(declaration("export default function render(props) {").as_deref(), Some("function render"));
        assert_eq!(declaration("class Pane(Base):").as_deref(), Some("class Pane"));
        assert_eq!(declaration("## Building").as_deref(), Some("## Building"));
        assert_eq!(declaration("let type = 3;"), None);
        assert_eq!(declaration("        self.timer.restart(150, cx);"), None);
    }

    #[test]
    fn a_change_outside_any_declaration_names_its_lines() {
        let old = "a\nb\nc\nd\ne\nf\ng\n";
        let new = "a\nb\nc\nD\ne\nf\ng\n";
        let file = FileDiff::new(old.into(), new.into());
        assert_eq!(file.hunks[0].header(), "@@ lines 2–6");
        assert_eq!(shown(5, false), 3);
        assert_eq!(shown(5, true), 5);
        assert_eq!(shown(2, false), 2);
    }

    #[test]
    fn a_line_is_found_in_its_hunk_or_the_next_one() {
        let file = FileDiff::new(BEFORE.into(), after().into());
        for split in [false, true] {
            // Line 20 of the new text is in the second hunk ("fn on_save").
            let (hunk, row) = file.row_of_line(20, split).unwrap();
            assert_eq!(hunk, 1);
            let new = if split { file.diff.side_row(row).new } else { file.diff.row(row).new };
            assert_eq!(new, Some(19), "the row shows that very line");
            // Line 2 is above every hunk: the first hunk's first row.
            assert_eq!(file.row_of_line(2, split), Some((0, if split { file.hunks[0].side_rows.start } else { file.hunks[0].rows.start })));
            // Past the end: the last hunk.
            assert_eq!(file.row_of_line(500, split).map(|(hunk, _)| hunk), Some(2));
        }
        assert_eq!(FileDiff::new("a\n".into(), "a\n".into()).row_of_line(1, false), None);
    }

    #[test]
    fn linear_scope_pass_matches_scope_of_across_languages_and_many_hunks() {
        let sample = "\
# Heading One
intro
## Heading Two
body

pub struct Foo {
    x: usize,
}

impl Foo {
    pub fn multi_line(
        a: usize,
        b: usize,
    ) -> usize {
        let one = a;
        let two = b;
        one + two
    }

    fn one_liner() { 1 }

    fn trailing() {
        done();
    }
}

class Pane:
    def draw(self):
        a = 1
        b = 2

    def hide(self):
        pass

def ruby_fn
    work()
end
";
        let lines: Vec<&str> = sample.lines().collect();
        let ranges: Vec<Range<usize>> = (0..lines.len()).map(|i| i..(i + 1).min(lines.len())).collect();
        let linear = scopes_for_hunks(&lines, &ranges);
        for (range, got) in ranges.iter().zip(linear.iter()) {
            assert_eq!(got, &scope_of(&lines, range.clone()), "mismatch for range {range:?}");
        }
        // Pure removals (empty changed ranges) including EOF.
        let empty_ranges: Vec<Range<usize>> = (0..=lines.len()).map(|i| i..i).collect();
        let linear_empty = scopes_for_hunks(&lines, &empty_ranges);
        for (range, got) in empty_ranges.iter().zip(linear_empty.iter()) {
            assert_eq!(got, &scope_of(&lines, range.clone()), "mismatch for empty range {range:?}");
        }
    }
}
