//! A file's change as the Changes view draws it: hunks with two lines of
//! context, each headed by the code it is in ("@@ impl GutterWatcher ·
//! lines 36–52"), and what Keep, Undo, Stage or Unstage of one hunk or one
//! line acts on. Pure: the view computes it off the UI thread from the two
//! texts and draws it.

use std::{ops::Range, sync::Arc};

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
        let diff = Diff::new(&old, &new, &DiffOptions::default());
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
    let lines: Vec<&str> = text.lines().collect();
    diff.hunks(CONTEXT)
        .into_iter()
        .map(|hunk| {
            let blocks = &diff.blocks()[hunk.blocks.clone()];
            let first = &blocks[0];
            let last = &blocks[blocks.len() - 1];
            let part = Part { old: first.old.start..last.old.end, new: first.new.start..last.new.end };
            let (shown, changed) = match side {
                Side::Old => (hunk.old.clone(), part.old.clone()),
                Side::New => (hunk.new.clone(), part.new.clone()),
            };
            let scope = scope_of(&lines, changed);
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

/// The code the change `changed` (lines of `lines`; empty where lines were
/// only removed) is in, as git's funcname names a hunk but read from the
/// change rather than from the context above it: the declaration the change
/// starts with, else the nearest declaration above it that still spans it.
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
}
