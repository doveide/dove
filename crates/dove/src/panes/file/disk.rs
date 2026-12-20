//! The file changing on disk under the editor ("Code tab · empty, loading
//! and error states", "Editor · changed on disk").
//!
//! Every project poll (and every git change) the pane looks at the file's
//! size and modified time. When they moved, it reads the file: a buffer
//! without unsaved edits takes the new text in place (the cursor, folds and
//! breakpoints outside the changed lines stay), while one with unsaved edits
//! keeps them and shows the banner: who changed the file and when, that the
//! edits are safe, and Compare, Keep mine, Load from disk and Merge both.
//! Nothing is lost until one of them is chosen.

use std::{
    ops::Range,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dove_diff::{Diff, DiffOptions};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{EditorState, LineBackground, LineBackgroundCollection, LineGap, RopeExt as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FilePanel, LineEnding, read_text};
use crate::{
    pages::changes::ai,
    project::NoticeLevel,
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// What the pane knows of the file on disk.
pub(super) struct DiskWatch {
    /// Modified time and length when the pane last read or wrote the file.
    stamp: Option<(SystemTime, u64)>,
    /// When the stamp was taken, to tell a git operation since from one
    /// before.
    stamped_at: SystemTime,
    checking: Task<()>,
    merging: Task<()>,
    /// The file changed on disk while the buffer had unsaved edits.
    pub(super) conflict: Option<Conflict>,
    /// The buffer's lines that differ from the disk's, while comparing.
    mine: LineBackgroundCollection,
}

/// The file on disk, different from the buffer and from what was loaded.
pub(super) struct Conflict {
    disk: String,
    line_ending: LineEnding,
    since: Instant,
    /// "git pull", "Worker"; `None` when nothing says.
    by: Option<SharedString>,
    comparing: bool,
    merging: bool,
    /// What the banner last counted: the saved text, the buffer and the
    /// blocks between them.
    counted: std::cell::RefCell<Option<(String, gpui_kit::component::input::Rope, usize)>>,
}

impl Conflict {
    /// The blocks `buffer` changed from `saved`, for the banner: diffed
    /// again only when either changed, not on every frame.
    fn edits(&self, saved: &str, buffer: &gpui_kit::component::input::Rope) -> usize {
        let mut counted = self.counted.borrow_mut();
        if let Some((was_saved, was_buffer, edits)) = &*counted
            && was_saved == saved
            && was_buffer == buffer
        {
            return *edits;
        }
        let edits = Diff::new(saved, &buffer.to_string(), &DiffOptions::default()).blocks().len();
        *counted = Some((saved.to_owned(), buffer.clone(), edits));
        edits
    }
}

impl DiskWatch {
    pub(super) fn new(editor: &Entity<EditorState>, path: &Path, cx: &mut App) -> Self {
        let mine = editor.update(cx, |editor, cx| editor.create_line_backgrounds_collection(Vec::new(), cx));
        Self {
            stamp: stamp(path),
            stamped_at: SystemTime::now(),
            checking: Task::ready(()),
            merging: Task::ready(()),
            conflict: None,
            mine,
        }
    }

    /// The pane read or wrote `path`: what is on disk is what it knows.
    pub(super) fn remember(&mut self, path: &Path) {
        self.stamp = stamp(path);
        self.stamped_at = SystemTime::now();
    }

    /// Whether `path` changed on disk since the pane last read or wrote it
    /// (and the poll has not looked yet).
    pub(super) fn moved(&self, path: &Path) -> bool {
        self.stamp.is_some() && stamp(path) != self.stamp
    }
}

/// `path`'s modified time and length.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    if crate::remote::fs::is_ssh_path(path) {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

impl FilePanel {
    /// Look whether the file changed on disk, and take the change in.
    pub(super) fn check_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.view_only || self.is_loading() || self.disk.stamp.is_none() || self.disk.merging() {
            return;
        }
        let path = self.path.clone();
        let known = self.disk.stamp;
        let read = cx.background_executor().spawn(async move {
            let now = stamp(&path);
            if now == known || now.is_none() {
                return None;
            }
            Some((now, read_text(&path).ok()))
        });
        self.disk.checking = cx.spawn_in(window, async move |this, cx| {
            let Some((now, text)) = read.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.disk.stamp = now;
                let Some((text, line_ending)) = text else {
                    return;
                };
                this.disk_changed(text, line_ending, window, cx);
            });
        });
    }

    fn disk_changed(&mut self, text: String, line_ending: LineEnding, window: &mut Window, cx: &mut Context<Self>) {
        let buffer = self.editor.read(cx).text().to_string();
        if text == buffer {
            // Saved by someone else as it is here: nothing to keep apart.
            self.saved = text;
            self.line_ending = line_ending;
            self.disk.conflict = None;
            self.on_edit(cx);
            return;
        }
        if text == self.saved {
            return;
        }
        if !self.dirty {
            self.saved = text.clone();
            self.line_ending = line_ending;
            self.disk.conflict = None;
            self.take_text(&text, window, cx);
            // The buffer is the file on disk again: servers that check on
            // save (rust-analyzer's cargo check) see what the agent wrote
            // (13675's E0599 under Worker's new call).
            if let Some(lsp) = &self.lsp {
                lsp.saved(cx);
            }
            return;
        }
        let by = self.changed_by(cx);
        let since = Instant::now();
        self.disk.conflict =
            Some(Conflict { disk: text, line_ending, since, by, comparing: false, merging: false, counted: Default::default() });
        self.show_comparison(cx);
        cx.notify();
    }

    /// Who changed the file: an agent editing it, else the git operation
    /// that ran since the pane last read it.
    fn changed_by(&self, cx: &mut App) -> Option<SharedString> {
        if let Some(agent) = tasks::agents_in_file(&self.path, cx).into_iter().find(|agent| agent.editing) {
            return Some(agent.agent.to_string().into());
        }
        let root = self.deps.project.read(cx).git_root()?.to_path_buf();
        let since = self.disk.stamped_at.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let log = std::fs::read_to_string(root.join(".git").join("logs").join("HEAD")).ok()?;
        reflog_op(log.lines().last()?, since).map(|op| format!("git {op}").into())
    }

    /// Make the buffer `text` with one edit per changed block, so what is
    /// tracked by place (the cursor, folds, breakpoints, marks) stays put
    /// outside the changed lines. The edits never focus or scroll this
    /// view: another view of the file, being typed in, keeps the focus.
    pub(super) fn take_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let buffer = self.editor.read(cx).text().to_string();
        let edits = block_edits(&buffer, text);
        self.editor.update(cx, |editor, cx| {
            editor.apply_edits_in_place(&edits, window, cx);
            // The blocks did not add up (a last line without its line
            // break): the whole text, then.
            if editor.text() != text {
                let all = 0..editor.text().len();
                editor.apply_edits_in_place(&[(all, text.to_string())], window, cx);
            }
        });
        self.on_edit(cx);
    }

    /// Keep mine: the buffer stays as it is; saving writes it over the file.
    fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.clear_disk_conflict(cx);
    }

    /// Forget the change on disk (kept apart, or saved over).
    pub(super) fn clear_disk_conflict(&mut self, cx: &mut Context<Self>) {
        if self.disk.conflict.take().is_some() {
            self.show_comparison(cx);
            cx.notify();
        }
    }

    /// Load from disk: the buffer becomes the file (Ctrl Z brings the edits
    /// back).
    fn load_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conflict) = self.disk.conflict.take() else {
            return;
        };
        self.saved = conflict.disk.clone();
        self.line_ending = conflict.line_ending;
        self.show_comparison(cx);
        self.take_text(&conflict.disk, window, cx);
    }

    /// Reload from Disk: the buffer becomes the file as it is on disk now,
    /// unsaved edits and all (Ctrl Z brings them back).
    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.view_only || self.is_loading() {
            return;
        }
        match read_text(&self.path) {
            Ok((text, line_ending)) => {
                self.take_saved(text, line_ending, window, cx);
                self.disk.remember(&self.path);
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("Couldn't read {}: {err}", self.name)),
        }
    }

    /// Revert File: the unsaved edits go and the buffer is the last saved
    /// text again, or the file on disk when it changed there meanwhile
    /// (Ctrl Z brings them back).
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty || self.view_only || self.is_loading() {
            return;
        }
        let (saved, line_ending) = match &self.disk.conflict {
            Some(conflict) => (conflict.disk.clone(), conflict.line_ending),
            None => (self.saved.clone(), self.line_ending),
        };
        self.take_saved(saved, line_ending, window, cx);
    }

    /// The buffer becomes `text`, which is what the file holds, in edits
    /// that keep the cursor, folds and marks outside the changed lines.
    fn take_saved(&mut self, text: String, line_ending: LineEnding, window: &mut Window, cx: &mut Context<Self>) {
        let error = self.load_error.take();
        self.line_ending = line_ending;
        self.clear_disk_conflict(cx);
        self.saved = text.clone();
        if error.is_some() {
            // The file could not be read before: there is no buffer to keep.
            self.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
            self.on_edit(cx);
            self.disk.remember(&self.path);
            self.sync_views(window, cx);
        } else {
            self.take_text(&text, window, cx);
        }
        // As `disk_changed`: the servers see the file as saved.
        if let Some(lsp) = &self.lsp {
            lsp.saved(cx);
        }
        cx.notify();
    }

    /// Compare: the file's lines shown in place over the buffer's that
    /// differ, or hidden again.
    fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        if let Some(conflict) = &mut self.disk.conflict {
            conflict.comparing = !conflict.comparing;
        }
        self.show_comparison(cx);
        cx.notify();
    }

    fn show_comparison(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let mut backgrounds = Vec::new();
        if let Some(conflict) = self.disk.conflict.as_ref().filter(|conflict| conflict.comparing) {
            let rope = self.editor.read(cx).text().clone();
            let buffer = rope.to_string();
            let lines = rope.lines_len().max(1);
            for block in Diff::new(&buffer, &conflict.disk, &DiffOptions::default()).blocks() {
                if block.old.is_empty() {
                    continue;
                }
                let first = block.old.start.min(lines - 1);
                let last = (block.old.end - 1).min(lines - 1);
                let range = rope.line_start_offset(first)..rope.line_end_offset(last);
                backgrounds.push(LineBackground::new(range, with_alpha(t.blue, 0x1a)));
            }
        }
        self.disk.mine.set(backgrounds, cx);
        self.set_line_gaps(cx);
    }

    /// While comparing: above each differing block, the file's lines.
    pub(super) fn disk_gaps(&self, cx: &App) -> Vec<LineGap> {
        let Some(conflict) = self.disk.conflict.as_ref().filter(|conflict| conflict.comparing) else {
            return Vec::new();
        };
        let line_height = tokens(cx).editor_line_height;
        let buffer = self.editor.read(cx).text().to_string();
        let disk_lines: Vec<String> = conflict.disk.lines().map(str::to_string).collect();
        Diff::new(&buffer, &conflict.disk, &DiffOptions::default())
            .blocks()
            .iter()
            .filter(|block| !block.new.is_empty())
            .map(|block| {
                let lines: Vec<String> = disk_lines.get(block.new.clone()).unwrap_or_default().to_vec();
                let height = line_height * lines.len() as f32;
                LineGap::new(block.old.start, height, move |_, cx| {
                    let t = tokens(cx);
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .block_mouse_except_scroll()
                        .children(lines.iter().map(|line| disk_line(line, line_height, &t)))
                        .into_any_element()
                })
            })
            .collect()
    }

    /// Merge both: the edits here and the file's changes since it was
    /// loaded, line by line; where both changed the same lines, the model
    /// writes one version that keeps what each meant.
    fn merge_both(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conflict) = self.disk.conflict.as_mut().filter(|conflict| !conflict.merging) else {
            return;
        };
        conflict.merging = true;
        let base = self.saved.clone();
        let mine = self.editor.read(cx).text().to_string();
        let at_click = mine.clone();
        let theirs = conflict.disk.clone();
        let theirs_name = conflict.by.clone().unwrap_or_else(|| "The file on disk".into());
        let place = self.deps.project.read(cx).relative(&self.path).unwrap_or_else(|| self.name.to_string());
        let never_send = crate::ai::never_send(Some(self.deps.project.read(cx).root()), &self.path);
        let merged = cx.background_executor().spawn(async move {
            let parts = merge3(&base, &mine, &theirs);
            if never_send && parts.iter().any(|part| matches!(part, MergePart::Conflict { .. })) {
                return Err(crate::ai::NEVER_SENT.to_string());
            }
            let mut text = String::new();
            for (ix, part) in parts.iter().enumerate() {
                match part {
                    MergePart::Clean(lines) => text.push_str(lines),
                    MergePart::Conflict { mine, theirs } => {
                        let before = context(&parts, ix, true);
                        let after = context(&parts, ix, false);
                        let prompt = ai::combine_prompt(&place, &before, mine.trim_end(), &theirs_name, theirs.trim_end(), &after);
                        let answer =
                            dove_agents::native::complete(ai::ROLE, ai::COMBINE_SYSTEM, &prompt).map_err(|error| format!("{error:#}"))?;
                        let (_, lines) = ai::combined(&answer).ok_or_else(|| "the model's answer had no merged lines".to_string())?;
                        for line in lines {
                            text.push_str(&line);
                            text.push('\n');
                        }
                    }
                }
            }
            if !ends_in_newline(&base, &mine, &theirs) && text.ends_with('\n') {
                text.pop();
            }
            Ok::<String, String>(text)
        });
        self.disk.merging = cx.spawn_in(window, async move |this, cx| {
            let merged = merged.await;
            let _ = this.update_in(cx, |this, window, cx| match merged {
                Ok(text) => {
                    let Some(mut conflict) = this.disk.conflict.take() else {
                        return;
                    };
                    // Text typed while the model worked is merged in too.
                    let now = this.editor.read(cx).text().to_string();
                    let Some(text) = with_typed(&at_click, &now, text) else {
                        conflict.merging = false;
                        this.disk.conflict = Some(conflict);
                        let text = format!("{} changed while merging: choose Merge both again", this.name);
                        notify(window, cx, NoticeLevel::Error, text);
                        cx.notify();
                        return;
                    };
                    this.saved = conflict.disk;
                    this.line_ending = conflict.line_ending;
                    this.show_comparison(cx);
                    this.take_text(&text, window, cx);
                }
                Err(error) => {
                    if let Some(conflict) = &mut this.disk.conflict {
                        conflict.merging = false;
                    }
                    notify(window, cx, NoticeLevel::Error, format!("Could not merge {}: {error}", this.name));
                    cx.notify();
                }
            });
        });
        cx.notify();
    }

    /// The banner under the breadcrumb.
    pub(super) fn render_disk_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let conflict = self.disk.conflict.as_ref()?;
        let t = tokens(cx);
        let edits = conflict.edits(&self.saved, self.editor.read(cx).text());
        let detail = changed_line(conflict.by.as_deref(), conflict.since.elapsed(), edits);
        let merging = conflict.merging;
        let comparing = conflict.comparing;
        let action = |id: &'static str, label: &'static str, run: fn(&mut FilePanel, &mut Window, &mut Context<FilePanel>)| {
            outline_button(id, label, &t).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| run(this, window, cx)))
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(7.))
                .pt(px(9.))
                .pb(px(10.))
                .px(px(12.))
                .bg(t.warning_surface)
                .border_b_1()
                .border_color(with_alpha(t.yellow, 0x59))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("{} changed on disk while you had unsaved edits", self.name)),
                        ),
                )
                .child(div().pl(px(21.)).text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(detail))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(21.))
                        .child(action("disk-compare", if comparing { "Hide compare" } else { "Compare" }, |this, _, cx| {
                            this.toggle_compare(cx)
                        }))
                        .child(action("disk-keep", "Keep mine", |this, _, cx| this.keep_mine(cx)))
                        .child(action("disk-load", "Load from disk", |this, window, cx| this.load_from_disk(window, cx)))
                        .child(div().flex_1())
                        .child(ai_button("disk-merge", if merging { "Merging…" } else { "Merge both" }, &t).when(!merging, |this| {
                            this.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.merge_both(window, cx)))
                        })),
                )
                .into_any_element(),
        )
    }
}

impl DiskWatch {
    fn merging(&self) -> bool {
        self.conflict.as_ref().is_some_and(|conflict| conflict.merging)
    }
}

/// A button of the editor's banners and empty states: outlined, 12px.
pub(super) fn outline_button(id: &'static str, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(23.))
        .pr(px(9.))
        .pl(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.text)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|style| style.bg(t.veil(0x0d)))
        .child(label.into())
}

/// The purple AI button ("Merge both").
fn ai_button(id: &'static str, label: &'static str, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(23.))
        .pr(px(10.))
        .pl(px(9.))
        .rounded(px(6.))
        .bg(with_alpha(t.purple, 0x24))
        .border_1()
        .border_color(with_alpha(t.purple, 0x73))
        .text_size(px(12.))
        .line_height(px(15.))
        .text_color(t.purple)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|style| style.bg(with_alpha(t.purple, 0x33)))
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        .child(label)
}

/// One of the file's lines while comparing: yellow tint and bar.
fn disk_line(line: &str, line_height: Pixels, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(line_height)
        .bg(with_alpha(t.yellow, 0x12))
        .child(div().flex_none().w(px(44.)))
        .child(div().flex_none().w(px(3.)).h_full().bg(t.yellow))
        .child(div().flex_none().w(px(10.)))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_family(t.mono_font.clone())
                .text_size(t.mono_size)
                .text_color(t.code_text)
                .child(SharedString::from(line.replace('\t', "    "))),
        )
}

/// "Changed by git pull · 10 s ago · your 3 edits are safe".
fn changed_line(by: Option<&str>, ago: Duration, edits: usize) -> String {
    let who = match by {
        Some(by) => format!("Changed by {by}"),
        None => "Changed outside dove".to_string(),
    };
    let edits = match edits {
        0 | 1 => "your edit is safe".to_string(),
        n => format!("your {n} edits are safe"),
    };
    format!("{who} · {} · {edits}", ago_text(ago))
}

fn ago_text(ago: Duration) -> String {
    let secs = ago.as_secs();
    match secs {
        0..5 => "just now".into(),
        5..60 => format!("{secs} s ago"),
        60..3600 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

/// What a line of `.git/logs/HEAD` did ("pull", "checkout", "merge"), when
/// it happened at or after `since` (seconds since the epoch).
fn reflog_op(line: &str, since: u64) -> Option<String> {
    let (head, message) = line.split_once('\t')?;
    let mut fields = head.rsplitn(3, ' ');
    let _zone = fields.next()?;
    let time: u64 = fields.next()?.parse().ok()?;
    if time < since {
        return None;
    }
    let op = message.split([':', ' ', '(']).next()?.trim();
    (!op.is_empty()).then(|| op.to_string())
}

/// The edits that turn `old` into `new`, block by block, each narrowed to
/// the characters that differ: byte ranges of `old` and their replacements,
/// in order.
fn block_edits(old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    let old_starts = line_starts(old);
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let at = |line: usize| old_starts.get(line).copied().unwrap_or(old.len());
    Diff::new(old, new, &DiffOptions::default())
        .blocks()
        .iter()
        .map(|block| {
            let range = at(block.old.start)..at(block.old.end);
            let text = new_lines.get(block.new.clone()).unwrap_or_default().concat();
            narrow_edit(&old[range.clone()], range.start, text)
        })
        .collect()
}

/// `before` (at `start`) replaced by `after`, without the characters both
/// begin and end with: a caret on the edited line in another view stays put
/// unless the change is before it.
fn narrow_edit(before: &str, start: usize, after: String) -> (Range<usize>, String) {
    let head: usize = before.chars().zip(after.chars()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum();
    let tail: usize =
        before[head..].chars().rev().zip(after[head..].chars().rev()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum();
    let range = start + head..start + before.len() - tail;
    (range, after[head..after.len() - tail].to_string())
}

/// The byte offset each line of `text` starts at.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(ix, _)| ix + 1).filter(|&ix| ix < text.len())).collect()
}

/// A stretch of a three-way merge.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MergePart {
    /// Lines both sides agree on (or only one side changed).
    Clean(String),
    /// Lines both sides changed, differently.
    Conflict { mine: String, theirs: String },
}

/// Whether the merge of `mine` and `theirs` ends in a line break: a side
/// that added or removed the last one wins, as with any other change.
fn ends_in_newline(base: &str, mine: &str, theirs: &str) -> bool {
    let ends = |text: &str| text.is_empty() || text.ends_with('\n');
    if ends(mine) == ends(base) { ends(theirs) } else { ends(mine) }
}

/// `merged` (made from the buffer as `at_click`) with what was typed since,
/// the buffer being `now`; `None` when the typing and the merge touched
/// the same lines.
fn with_typed(at_click: &str, now: &str, merged: String) -> Option<String> {
    if now == at_click {
        return Some(merged);
    }
    merge3(at_click, now, &merged)
        .into_iter()
        .map(|part| match part {
            MergePart::Clean(text) => Some(text),
            MergePart::Conflict { .. } => None,
        })
        .collect()
}

/// Merge `mine` and `theirs`, both changed from `base`, line by line. A last
/// line without a line break is merged as a line too.
fn merge3(base: &str, mine: &str, theirs: &str) -> Vec<MergePart> {
    let line = |text: &str| if text.is_empty() || text.ends_with('\n') { text.to_string() } else { format!("{text}\n") };
    let mut parts = merge_lines(&line(base), &line(mine), &line(theirs));
    if !ends_in_newline(base, mine, theirs) {
        match parts.last_mut() {
            Some(MergePart::Clean(text)) => {
                text.pop();
            }
            Some(MergePart::Conflict { mine, theirs }) => {
                for side in [mine, theirs] {
                    if side.ends_with('\n') {
                        side.pop();
                    }
                }
            }
            None => {}
        }
    }
    parts
}

/// [`merge3`] of texts whose every line ends in a line break.
fn merge_lines(base: &str, mine: &str, theirs: &str) -> Vec<MergePart> {
    let base_lines: Vec<&str> = base.split_inclusive('\n').collect();
    let mine_lines: Vec<&str> = mine.split_inclusive('\n').collect();
    let theirs_lines: Vec<&str> = theirs.split_inclusive('\n').collect();
    // Each side's changes as (base lines, its lines).
    let changes = |text: &str| -> Vec<(Range<usize>, Range<usize>)> {
        Diff::new(base, text, &DiffOptions::default()).blocks().iter().map(|block| (block.old.clone(), block.new.clone())).collect()
    };
    let (ours, others) = (changes(mine), changes(theirs));
    let mut parts: Vec<MergePart> = Vec::new();
    let push_clean = |parts: &mut Vec<MergePart>, text: String| {
        if text.is_empty() {
            return;
        }
        match parts.last_mut() {
            Some(MergePart::Clean(last)) => last.push_str(&text),
            _ => parts.push(MergePart::Clean(text)),
        }
    };
    let (mut i, mut j) = (0, 0);
    // Where each side's text is, for a base line outside its changes.
    let (mut mine_delta, mut theirs_delta): (isize, isize) = (0, 0);
    let mut base_at = 0;
    let shift = |line: usize, delta: isize| (line as isize + delta).max(0) as usize;
    while i < ours.len() || j < others.len() {
        // The next cluster: changes of either side that overlap or touch.
        let start = match (ours.get(i), others.get(j)) {
            (Some(a), Some(b)) => a.0.start.min(b.0.start),
            (Some(a), None) => a.0.start,
            (None, Some(b)) => b.0.start,
            (None, None) => break,
        };
        push_clean(&mut parts, base_lines[base_at..start].concat());
        let mut end = start;
        let (first_i, first_j) = (i, j);
        loop {
            let mut grew = false;
            while let Some(change) = ours.get(i) {
                if change.0.start > end {
                    break;
                }
                end = end.max(change.0.end);
                i += 1;
                grew = true;
            }
            while let Some(change) = others.get(j) {
                if change.0.start > end {
                    break;
                }
                end = end.max(change.0.end);
                j += 1;
                grew = true;
            }
            if !grew {
                break;
            }
        }
        let side_text = |lines: &[&str], changes: &[(Range<usize>, Range<usize>)], delta: isize| {
            let growth: isize = changes.iter().map(|(old, new)| new.len() as isize - old.len() as isize).sum();
            let from = shift(start, delta);
            let to = shift(end, delta + growth).min(lines.len());
            (lines[from.min(to)..to].concat(), growth)
        };
        let (mine_text, mine_growth) = side_text(&mine_lines, &ours[first_i..i], mine_delta);
        let (theirs_text, theirs_growth) = side_text(&theirs_lines, &others[first_j..j], theirs_delta);
        let (mine_changed, theirs_changed) = (i > first_i, j > first_j);
        if !theirs_changed || mine_text == theirs_text {
            push_clean(&mut parts, mine_text);
        } else if !mine_changed {
            push_clean(&mut parts, theirs_text);
        } else {
            parts.push(MergePart::Conflict { mine: mine_text, theirs: theirs_text });
        }
        mine_delta += mine_growth;
        theirs_delta += theirs_growth;
        base_at = end;
    }
    push_clean(&mut parts, base_lines[base_at.min(base_lines.len())..].concat());
    parts
}

/// Up to three clean lines next to conflict `ix`: before it, or after.
fn context(parts: &[MergePart], ix: usize, before: bool) -> String {
    let neighbour = if before { ix.checked_sub(1).and_then(|ix| parts.get(ix)) } else { parts.get(ix + 1) };
    let Some(MergePart::Clean(text)) = neighbour else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().collect();
    let taken = if before { &lines[lines.len().saturating_sub(3)..] } else { &lines[..lines.len().min(3)] };
    taken.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    fn clean(parts: &[MergePart]) -> Option<String> {
        parts
            .iter()
            .map(|part| match part {
                MergePart::Clean(text) => Some(text.as_str()),
                MergePart::Conflict { .. } => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|texts| texts.concat())
    }

    #[test]
    fn changes_to_different_lines_merge_cleanly() {
        let base = "a\nb\nc\nd\ne\n";
        let mine = "a\nB\nc\nd\ne\n";
        let theirs = "a\nb\nc\nd\nE\nf\n";
        assert_eq!(clean(&merge3(base, mine, theirs)).as_deref(), Some("a\nB\nc\nd\nE\nf\n"));
    }

    #[test]
    fn lines_added_on_one_side_shift_the_other_sides_change() {
        let base = "one\ntwo\nthree\nfour\nfive\n";
        let mine = "zero\none\ntwo\nthree\nfour\nfive\n";
        let theirs = "one\ntwo\nthree\nfour\nFIVE\n";
        assert_eq!(clean(&merge3(base, mine, theirs)).as_deref(), Some("zero\none\ntwo\nthree\nfour\nFIVE\n"));
    }

    #[test]
    fn the_same_change_on_both_sides_is_taken_once() {
        let base = "a\nb\nc\n";
        let both = "a\nX\nc\n";
        assert_eq!(clean(&merge3(base, both, both)).as_deref(), Some(both));
    }

    #[test]
    fn different_changes_to_the_same_lines_conflict() {
        let base = "a\nb\nc\n";
        let parts = merge3(base, "a\nmine\nc\n", "a\ntheirs\nc\n");
        assert_eq!(
            parts,
            vec![
                MergePart::Clean("a\n".into()),
                MergePart::Conflict { mine: "mine\n".into(), theirs: "theirs\n".into() },
                MergePart::Clean("c\n".into()),
            ]
        );
        assert_eq!(context(&parts, 1, true), "a");
        assert_eq!(context(&parts, 1, false), "c");
    }

    #[test]
    fn block_edits_rebuild_the_new_text() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nc\nd\ne\n";
        let mut text = old.to_string();
        for (range, replacement) in block_edits(old, new).into_iter().rev() {
            text.replace_range(range, &replacement);
        }
        assert_eq!(text, new);
    }

    #[test]
    fn block_edits_change_only_the_differing_characters() {
        assert_eq!(block_edits("a\nhello world\nc\n", "a\nhello big world\nc\n"), vec![(8..8, "big ".to_string())]);
        assert_eq!(block_edits("é ö\n", "é ü\n"), vec![(3..5, "ü".to_string())]);
        assert_eq!(block_edits("aa\n", "a\n"), vec![(1..2, String::new())]);
    }

    #[test]
    fn the_reflog_names_a_recent_operation() {
        let line = "0a1b 2c3d Ana <ana@example.com> 1765000000 +0100\tpull: Fast-forward";
        assert_eq!(reflog_op(line, 1_764_999_990).as_deref(), Some("pull"));
        assert_eq!(reflog_op(line, 1_765_000_001), None);
        let checkout = "0a1b 2c3d Ana <ana@example.com> 1765000000 +0100\tcheckout: moving from main to feat";
        assert_eq!(reflog_op(checkout, 0).as_deref(), Some("checkout"));
        let rebase = "0a1b 2c3d Ana <ana@example.com> 1765000000 +0100\trebase (finish): returning";
        assert_eq!(reflog_op(rebase, 0).as_deref(), Some("rebase"));
    }

    #[test]
    fn the_banner_line_says_who_when_and_how_many_edits() {
        assert_eq!(changed_line(Some("git pull"), Duration::from_secs(10), 3), "Changed by git pull · 10 s ago · your 3 edits are safe");
        assert_eq!(changed_line(None, Duration::from_secs(130), 1), "Changed outside dove · 2 min ago · your edit is safe");
    }

    #[test]
    fn a_last_line_without_a_line_break_stays_a_line_of_its_own() {
        assert_eq!(clean(&merge3("a\nb", "a\nb\nc", "A\nb")).as_deref(), Some("A\nb\nc"));
        assert_eq!(clean(&merge3("a\nb\nc", "a\nb\nC", "A\nb\nc")).as_deref(), Some("A\nb\nC"));
        assert_eq!(clean(&merge3("a\nb\n", "a\nb", "A\nb\n")).as_deref(), Some("A\nb"));
        assert_eq!(clean(&merge3("a\nb", "a\nb", "A\nb\n")).as_deref(), Some("A\nb\n"));
        assert!(!ends_in_newline("a\nb", "a\nb\nc", "A\nb"));
    }

    #[test]
    fn text_typed_during_a_merge_is_kept() {
        assert_eq!(with_typed("a\nb\nc\n", "a\nb\nc\nd\n", "A\nb\nc\n".into()).as_deref(), Some("A\nb\nc\nd\n"));
        assert_eq!(with_typed("a\nb\n", "a\nb\n", "A\nb\n".into()).as_deref(), Some("A\nb\n"));
        assert_eq!(with_typed("a\nb\n", "x\nb\n", "A\nb\n".into()), None);
    }

    #[test]
    fn the_banner_counts_the_edits_again_only_when_a_text_changed() {
        let conflict = Conflict {
            disk: String::new(),
            line_ending: LineEnding::Lf,
            since: Instant::now(),
            by: None,
            comparing: false,
            merging: false,
            counted: Default::default(),
        };
        let saved = "a\nb\nc\n".repeat(1_000);
        let mut buffer = gpui_kit::component::input::Rope::from(format!("x\n{saved}").as_str());
        assert_eq!(conflict.edits(&saved, &buffer), 1);
        // Drawn again with the same texts: the count kept, no diff.
        conflict.counted.borrow_mut().as_mut().unwrap().2 = 99;
        assert_eq!(conflict.edits(&saved, &buffer), 99);
        buffer.insert(buffer.len(), "y\n");
        assert_eq!(conflict.edits(&saved, &buffer), 2);
        assert_eq!(conflict.edits(&saved[2..], &buffer), 2, "the saved text changed: counted again");
    }
}
