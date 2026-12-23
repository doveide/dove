//! Git diff hunk operations in the file editor: staging, undoable in-buffer
//! resetting, and inline hunk diff preview (`LineGap`).

use std::{ops::Range, path::Path, time::Duration};

use dove_diff::{Diff, DiffOptions};
use dove_git::patch::{PatchMode, build_patch};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{LineGap, RopeExt as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::FilePanel;
use crate::{
    changes::{Onto, Part, part_patch, undo_part},
    kit::Btn,
    project::NoticeLevel,
    theme::{tokens, with_alpha},
    workspace::notify,
};

/// Height of the inline hunk preview header bar.
const PREVIEW_BAR_HEIGHT: f32 = 28.;
/// Maximum removed lines shown directly inside an inline hunk preview.
const MAX_PREVIEW_REMOVED: usize = 12;
/// Maximum UTF-8 byte length rendered per removed preview line.
const MAX_PREVIEW_LINE_BYTES: usize = 512;

/// Matched git diff hunk(s) or selected sub-range for staging or resetting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HunkSelection {
    pub part: Part,
    pub block_count: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub anchor_range: Range<usize>,
}

impl HunkSelection {
    /// Human-readable summary for status/toast notifications.
    pub(crate) fn summary(&self) -> String {
        let total = self.added_lines + self.removed_lines;
        if self.block_count > 1 {
            format!("{} hunks ({total} lines)", self.block_count)
        } else if total == 1 {
            "hunk (1 line)".to_owned()
        } else {
            format!("hunk ({total} lines)")
        }
    }
}

/// Minimal byte-range replacement that resets a hunk in the editor buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResetEdit {
    pub replace_range: Range<usize>,
    pub replacement: String,
    pub summary: String,
}

/// Inline preview of the git diff hunk covering the cursor line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HunkPreview {
    /// 0-based line range in the current buffer where the hunk sits.
    pub new_lines: Range<usize>,
    /// Lines present in the git index that were removed or replaced.
    pub removed: Vec<String>,
    /// Number of added lines in the current buffer for this hunk.
    pub added_count: usize,
    /// Unified diff style range label (e.g. `-10,2 +10,4`).
    pub header: String,
}

impl HunkPreview {
    fn inline_rows(&self) -> usize {
        if self.removed.is_empty() {
            0
        } else if self.removed.len() > MAX_PREVIEW_REMOVED {
            MAX_PREVIEW_REMOVED + 1
        } else {
            self.removed.len()
        }
    }
}

/// Find the git diff hunk covering a cursor line (`is_selection == false`) or
/// all hunks / selected lines intersecting `line_range` (`is_selection == true`).
///
/// `line_range` uses 0-based half-open line indices (`start..end`, with
/// `end > start`).
pub(crate) fn find_hunk_selection(index: &str, buffer: &str, line_range: Range<usize>, is_selection: bool) -> Option<HunkSelection> {
    let diff = Diff::new(index, buffer, &DiffOptions::default());
    let new_line_count = diff.new_lines().len();
    let sel_start = line_range.start;
    let sel_end = line_range.end.max(sel_start + 1);

    if !is_selection {
        let line = sel_start;
        let block = diff.blocks().iter().find(|block| {
            block.new.contains(&line)
                || (block.new.is_empty() && (block.new.start == line || (block.new.start == new_line_count && line + 1 == block.new.start)))
        })?;
        return Some(HunkSelection {
            part: Part { old: block.old.clone(), new: block.new.clone() },
            block_count: 1,
            added_lines: block.new.len(),
            removed_lines: block.old.len(),
            anchor_range: block.new.clone(),
        });
    }

    let mut matched = Vec::new();
    for block in diff.blocks() {
        let intersects = if block.new.is_empty() {
            block.new.start >= sel_start && block.new.start <= sel_end
        } else {
            block.new.start < sel_end && sel_start < block.new.end
        };
        if intersects {
            matched.push(block);
        }
    }
    if matched.is_empty() {
        return None;
    }

    let mut old_start = usize::MAX;
    let mut old_end = 0usize;
    let mut new_start = usize::MAX;
    let mut new_end = 0usize;
    let mut added_lines = 0usize;
    let mut removed_lines = 0usize;

    for block in &matched {
        if block.new.is_empty() {
            old_start = old_start.min(block.old.start);
            old_end = old_end.max(block.old.end);
            removed_lines += block.old.len();
            continue;
        }
        let picked_new = block.new.start.max(sel_start)..block.new.end.min(sel_end);
        let full_new = picked_new == block.new;
        if !picked_new.is_empty() {
            new_start = new_start.min(picked_new.start);
            new_end = new_end.max(picked_new.end);
            added_lines += picked_new.len();
        }
        if full_new {
            if !block.old.is_empty() {
                old_start = old_start.min(block.old.start);
                old_end = old_end.max(block.old.end);
                removed_lines += block.old.len();
            }
        } else if !block.old.is_empty() && block.old.len() == block.new.len() {
            // 1:1 replacement: map the exact selected slice onto the old lines.
            let offset = picked_new.start - block.new.start;
            let mapped_old = (block.old.start + offset)..(block.old.start + offset + picked_new.len());
            old_start = old_start.min(mapped_old.start);
            old_end = old_end.max(mapped_old.end);
            removed_lines += mapped_old.len();
        } else if !block.old.is_empty() && picked_new.start == block.new.start {
            old_start = old_start.min(block.old.start);
            old_end = old_end.max(block.old.end);
            removed_lines += block.old.len();
        }
    }

    let old = if old_start <= old_end && old_start != usize::MAX { old_start..old_end } else { 0..0 };
    let new = if new_start <= new_end && new_start != usize::MAX { new_start..new_end } else { 0..0 };
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let anchor_start = matched.first().map_or(sel_start, |b| b.new.start);
    let anchor_end = matched.last().map_or(sel_end, |b| b.new.end);
    Some(HunkSelection {
        part: Part { old, new },
        block_count: matched.len(),
        added_lines,
        removed_lines,
        anchor_range: anchor_start..anchor_end,
    })
}

/// Build the unified diff patch that stages `part` from `buffer` onto `index`.
pub(crate) fn build_stage_patch(index: &str, buffer: &str, relative: &str, tracked: bool, part: &Part) -> Option<String> {
    let old_path = tracked.then_some(relative);
    let patch = part_patch(index, buffer, old_path, Some(relative), part, Onto::Index);
    build_patch(&patch.file, &|hunk, line| patch.picks(hunk, line), PatchMode::Forward)
}

/// Compute the minimal atomic buffer edit that resets the hunk(s) in
/// `line_range` back to `index`, keeping all other lines intact.
pub(crate) fn compute_reset_edit(index: &str, buffer: &str, line_range: Range<usize>, is_selection: bool) -> Option<ResetEdit> {
    let selection = find_hunk_selection(index, buffer, line_range, is_selection)?;
    let reverted = undo_part(index, buffer, &selection.part)?;
    let (replace_range, replacement) = minimal_byte_diff(buffer, &reverted)?;
    Some(ResetEdit { replace_range, replacement, summary: selection.summary() })
}

/// Compute the minimal UTF-8 safe byte replacement turning `before` into `after`.
fn minimal_byte_diff(before: &str, after: &str) -> Option<(Range<usize>, String)> {
    if before == after {
        return None;
    }
    let prefix = before.bytes().zip(after.bytes()).take_while(|(a, b)| a == b).count();
    let prefix = floor_char_boundary(before, prefix).min(floor_char_boundary(after, prefix));

    let before_tail = &before[prefix..];
    let after_tail = &after[prefix..];
    let suffix = before_tail.bytes().rev().zip(after_tail.bytes().rev()).take_while(|(a, b)| a == b).count();
    let before_end = ceil_char_boundary(before, before.len() - suffix);
    let suffix = before.len() - before_end;
    let after_end = after.len().saturating_sub(suffix);
    let after_end = if after.is_char_boundary(after_end) { after_end } else { ceil_char_boundary(after, after_end) };

    let before_end = before_end.max(prefix);
    let after_end = after_end.max(prefix);
    Some((prefix..before_end, after[prefix..after_end].to_owned()))
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// Build an inline [`HunkPreview`] for the git diff hunk covering 0-based `line`.
pub(crate) fn preview_hunk_at(index: &str, buffer: &str, line: usize) -> Option<HunkPreview> {
    let diff = Diff::new(index, buffer, &DiffOptions::default());
    let new_line_count = diff.new_lines().len();
    let block = diff.blocks().iter().find(|block| {
        block.new.contains(&line)
            || (block.new.is_empty() && (block.new.start == line || (block.new.start == new_line_count && line + 1 == block.new.start)))
    })?;
    let removed = block.old.clone().map(|row| diff.old_lines().line(index, row).to_owned()).collect();
    let old_start = if block.old.is_empty() { block.old.start } else { block.old.start + 1 };
    let new_start = if block.new.is_empty() { block.new.start } else { block.new.start + 1 };
    let header = format!("-{},{} +{},{}", old_start, block.old.len(), new_start, block.new.len());
    Some(HunkPreview { new_lines: block.new.clone(), removed, added_count: block.new.len(), header })
}

/// Read the git index content of `relative` in `root`, returning `(raw_text, tracked)`.
/// Line endings (`\r\n` vs `\n`) are preserved verbatim so `stage_hunk` generates
/// patches matching CRLF-tracked blobs in `git apply --cached`.
fn read_index_text(root: &Path, relative: &str) -> anyhow::Result<(String, bool)> {
    let reader = dove_git::compare::Reader::open(root)?;
    match reader.index(relative)? {
        Some(bytes) => Ok((String::from_utf8(bytes)?, true)),
        None => Ok((String::new(), false)),
    }
}

impl FilePanel {
    /// Current 0-based half-open line range and whether the user has an active
    /// non-empty selection.
    fn hunk_line_range(&self, cx: &App) -> (Range<usize>, bool) {
        let editor = self.editor.read(cx);
        let range = editor.selected_range();
        let rope = editor.text();
        if range.is_empty() {
            let row = editor.cursor_position().line as usize;
            return (row..row + 1, false);
        }
        let start_row = rope.offset_to_point(range.start.min(rope.len())).row;
        let end_offset = range.end.min(rope.len());
        let end_point = rope.offset_to_point(end_offset);
        let end_row = if end_point.row > start_row && end_point.column == 0 { end_point.row } else { end_point.row + 1 };
        (start_row..end_row.max(start_row + 1), true)
    }

    /// `dove::StageHunk`: stage the git diff hunk under the cursor (or selected
    /// lines within a hunk) into the git index and refresh the gutter.
    pub(crate) fn stage_hunk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (line_range, is_selection) = self.hunk_line_range(cx);
        self.stage_hunk_in(line_range, is_selection, window, cx);
    }

    fn stage_hunk_in(&mut self, line_range: Range<usize>, is_selection: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.is_loading() {
            return;
        }
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (project.git_root().map(Path::to_path_buf), project.git_relative(&self.path)) else {
            notify(window, cx, NoticeLevel::Info, "This file is not in a Git repository");
            return;
        };
        let buffer = self.editor.read(cx).text().to_string().replace("\r\n", "\n");
        let dirty = self.dirty;
        let job = cx.background_executor().spawn(async move {
            let (index, tracked) = read_index_text(&root, &relative)?;
            if !tracked && dirty {
                anyhow::bail!("save this untracked file before staging it");
            }
            let selection = find_hunk_selection(&index, &buffer, line_range, is_selection)
                .ok_or_else(|| anyhow::anyhow!("there is no git change on this line"))?;
            let patch = build_stage_patch(&index, &buffer, &relative, tracked, &selection.part)
                .ok_or_else(|| anyhow::anyhow!("there is no git change to stage"))?;
            if tracked {
                dove_git::patch::apply_cached_patch(&root, &patch)?;
            } else {
                dove_git::stage(&root, &[relative])?;
            }
            Ok::<String, anyhow::Error>(selection.summary())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
                Ok(summary) => {
                    this.hunk_preview = None;
                    this.set_line_gaps(cx);
                    this.deps.project.update(cx, |project, cx| project.refresh_git(cx));
                    this.schedule_diff(Duration::ZERO, cx);
                    notify(window, cx, NoticeLevel::Info, format!("Staged {summary}"));
                }
            });
        })
        .detach();
    }

    /// `dove::ResetHunk`: revert the git diff hunk under the cursor (or
    /// selected lines) back to the git index directly in the editor buffer,
    /// preserving undo history, and refresh the gutter.
    pub(crate) fn reset_hunk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (line_range, is_selection) = self.hunk_line_range(cx);
        self.reset_hunk_in(line_range, is_selection, window, cx);
    }

    fn reset_hunk_in(&mut self, line_range: Range<usize>, is_selection: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.view_only || self.is_loading() {
            return;
        }
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (project.git_root().map(Path::to_path_buf), project.git_relative(&self.path)) else {
            notify(window, cx, NoticeLevel::Info, "This file is not in a Git repository");
            return;
        };
        let buffer = self.editor.read(cx).text().to_string();
        let job = cx.background_executor().spawn(async move {
            let (raw_index, tracked) = read_index_text(&root, &relative)?;
            if !tracked {
                anyhow::bail!("this file is untracked and has no index version to reset to");
            }
            let index = raw_index.replace("\r\n", "\n");
            let edit = compute_reset_edit(&index, &buffer, line_range, is_selection)
                .ok_or_else(|| anyhow::anyhow!("there is no git change on this line"))?;
            Ok::<(ResetEdit, String), anyhow::Error>((edit, buffer))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
                Ok((edit, original_buffer)) => {
                    let current = this.editor.read(cx).text().to_string();
                    if current != original_buffer {
                        notify(window, cx, NoticeLevel::Info, "Buffer changed before hunk reset finished");
                        return;
                    }
                    let cursor_after = edit.replace_range.start;
                    this.editor.update(cx, |editor, cx| {
                        editor.set_selected_range(edit.replace_range.clone(), cx);
                        editor.replace(edit.replacement.clone(), window, cx);
                        editor.set_selected_range(cursor_after..cursor_after, cx);
                    });
                    this.hunk_preview = None;
                    this.on_edit(cx);
                    this.schedule_diff(Duration::ZERO, cx);
                    notify(window, cx, NoticeLevel::Info, format!("Reset {}", edit.summary));
                }
            });
        })
        .detach();
    }

    /// `dove::PreviewHunk`: toggle an inline git diff preview (`LineGap`) for
    /// the hunk under the cursor.
    pub(crate) fn toggle_preview_hunk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load_error.is_some() || self.rendered || self.is_loading() {
            return;
        }
        let line = self.editor.read(cx).cursor_position().line as usize;
        if let Some(existing) = &self.hunk_preview
            && (existing.new_lines.contains(&line) || (existing.new_lines.is_empty() && existing.new_lines.start == line))
        {
            self.hunk_preview = None;
            self.set_line_gaps(cx);
            cx.notify();
            return;
        }
        let project = self.deps.project.read(cx);
        let (Some(root), Some(relative)) = (project.git_root().map(Path::to_path_buf), project.git_relative(&self.path)) else {
            notify(window, cx, NoticeLevel::Info, "This file is not in a Git repository");
            return;
        };
        let buffer = self.editor.read(cx).text().to_string().replace("\r\n", "\n");
        let job = cx.background_executor().spawn(async move {
            let (raw_index, _) = read_index_text(&root, &relative)?;
            let index = raw_index.replace("\r\n", "\n");
            Ok::<Option<HunkPreview>, anyhow::Error>(preview_hunk_at(&index, &buffer, line))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
                Ok(Some(preview)) => {
                    this.hunk_preview = Some(preview);
                    this.set_line_gaps(cx);
                    cx.notify();
                }
                Ok(None) => {
                    if this.hunk_preview.take().is_some() {
                        this.set_line_gaps(cx);
                        cx.notify();
                    } else {
                        notify(window, cx, NoticeLevel::Info, "No git change on this line");
                    }
                }
            });
        })
        .detach();
    }

    /// Close the inline hunk preview when open. Returns whether one was closed.
    pub(super) fn close_preview_hunk(&mut self, cx: &mut Context<Self>) -> bool {
        if self.hunk_preview.take().is_some() {
            self.set_line_gaps(cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Inline `LineGap` for the active git hunk preview, if any.
    pub(super) fn hunk_preview_gaps(&self, panel: WeakEntity<FilePanel>, cx: &App) -> Vec<LineGap> {
        let Some(preview) = &self.hunk_preview else {
            return Vec::new();
        };
        let line_height = f32::from(tokens(cx).editor_line_height);
        let height = PREVIEW_BAR_HEIGHT + preview.inline_rows() as f32 * line_height;
        let anchor = preview.new_lines.start;
        let preview = preview.clone();
        vec![LineGap::new(anchor, px(height), move |_, cx| render_hunk_preview(&preview, panel.clone(), cx))]
    }
}

fn render_hunk_preview(preview: &HunkPreview, panel: WeakEntity<FilePanel>, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let line_height = t.editor_line_height;
    let stage_panel = panel.clone();
    let reset_panel = panel.clone();
    let close_panel = panel;
    let preview_target = preview.new_lines.start..preview.new_lines.end.max(preview.new_lines.start + 1);
    let reset_target = preview_target.clone();
    let stage_target = preview_target;
    let shown = preview.removed.len().min(MAX_PREVIEW_REMOVED);
    let omitted = preview.removed.len().saturating_sub(shown);
    let stats = match (preview.added_count, preview.removed.len()) {
        (a, 0) => format!("+{a} added"),
        (0, r) => format!("−{r} removed"),
        (a, r) => format!("+{a} −{r}"),
    };

    div()
        .id("git-hunk-preview")
        .flex()
        .flex_col()
        .w_full()
        .block_mouse_except_scroll()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(PREVIEW_BAR_HEIGHT))
                .pl(px(57.))
                .pr(px(12.))
                .gap(px(8.))
                .bg(with_alpha(t.git_modified, 0x18))
                .border_t_1()
                .border_b_1()
                .border_color(t.border_subtle)
                .font_family(t.ui_font.clone())
                .text_size(px(12.))
                .child(Icon::new(IconName::GitCompare).size(px(13.)).text_color(t.git_modified))
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.text).child("Git hunk"))
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(preview.header.clone()),
                )
                .child(div().flex_none().text_color(t.text_secondary).child(stats))
                .child(div().flex_1())
                .child(Btn::new("hunk-preview-reset", "Reset").small().on_click(move |_, window, cx| {
                    let target = reset_target.clone();
                    let _ = reset_panel.update(cx, |this, cx| this.reset_hunk_in(target, false, window, cx));
                }))
                .child(Btn::new("hunk-preview-stage", "Stage").small().primary().on_click(move |_, window, cx| {
                    let target = stage_target.clone();
                    let _ = stage_panel.update(cx, |this, cx| this.stage_hunk_in(target, false, window, cx));
                }))
                .child(
                    div()
                        .id("hunk-preview-close")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                        .on_click(move |_, _, cx| {
                            let _ = close_panel.update(cx, |this, cx| {
                                this.close_preview_hunk(cx);
                            });
                        }),
                ),
        )
        .children(preview.removed.iter().take(shown).map(|line| {
            let trimmed = if line.len() > MAX_PREVIEW_LINE_BYTES {
                let end = floor_char_boundary(line, MAX_PREVIEW_LINE_BYTES);
                format!("{}…", &line[..end])
            } else {
                line.clone()
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(line_height)
                .bg(with_alpha(t.red, 0x16))
                .child(
                    div()
                        .flex_none()
                        .w(px(44.))
                        .pr(px(12.))
                        .text_right()
                        .font_family(t.mono_font.clone())
                        .text_size(t.mono_size)
                        .text_color(t.red)
                        .child("−"),
                )
                .child(div().flex_none().w(px(3.)).h_full().bg(crate::theme::derive_vivid(t.red)))
                .child(div().flex_none().w(px(10.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .font_family(t.mono_font.clone())
                        .text_size(t.mono_size)
                        .text_color(t.text_secondary)
                        .child(trimmed),
                )
        }))
        .when(omitted > 0, |this| {
            this.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .h(line_height)
                    .bg(with_alpha(t.red, 0x12))
                    .child(div().flex_none().w(px(44.)))
                    .child(div().flex_none().w(px(3.)).h_full().bg(crate::theme::derive_vivid(t.red)))
                    .child(div().flex_none().w(px(10.)))
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.ui_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("… {omitted} more removed lines")),
                    ),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn apply_reset(buffer: &str, edit: &ResetEdit) -> String {
        let mut out = String::with_capacity(buffer.len() + edit.replacement.len());
        out.push_str(&buffer[..edit.replace_range.start]);
        out.push_str(&edit.replacement);
        out.push_str(&buffer[edit.replace_range.end..]);
        out
    }

    #[test]
    fn finds_hunk_at_cursor_and_resets_only_that_hunk() {
        let index = "line 0\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n";
        let buffer = "line 0\nLINE 1\nline 2\nline 3\nline 4\nline 5\nLINE 6\nline 7\n";

        // Cursor on unchanged line -> None.
        assert!(find_hunk_selection(index, buffer, 3..4, false).is_none());

        // Cursor on first modified hunk (line 1) -> resets only line 1, keeping line 6 modified.
        let edit = compute_reset_edit(index, buffer, 1..2, false).unwrap();
        assert_eq!(apply_reset(buffer, &edit), "line 0\nline 1\nline 2\nline 3\nline 4\nline 5\nLINE 6\nline 7\n");
        // Verify minimal byte diff touches only the changed line.
        assert!(edit.replace_range.len() < 16);

        // Cursor on second modified hunk (line 6) -> resets only line 6.
        let edit2 = compute_reset_edit(index, buffer, 6..7, false).unwrap();
        assert_eq!(apply_reset(buffer, &edit2), "line 0\nLINE 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n");
    }

    #[test]
    fn selected_range_inside_a_hunk_stages_and_resets_only_selected_lines() {
        let index = "a\nb\nc\nd\ne\n";
        let buffer = "a\nB\nC\nd\ne\n";

        // Select only line 2 (`C`) inside the two-line replacement (`b, c` -> `B, C`).
        let sel = find_hunk_selection(index, buffer, 2..3, true).unwrap();
        assert_eq!(sel.part, Part { old: 2..3, new: 2..3 });

        let patch = build_stage_patch(index, buffer, "file.txt", true, &sel.part).unwrap();
        assert!(patch.contains("-c\n+C\n"), "patch should stage only line c -> C, got:\n{patch}");
        assert!(!patch.contains("-b\n"), "patch must not stage unselected line b, got:\n{patch}");

        let reset = compute_reset_edit(index, buffer, 2..3, true).unwrap();
        assert_eq!(apply_reset(buffer, &reset), "a\nB\nc\nd\ne\n");
    }

    #[test]
    fn multi_hunk_selection_resets_all_intersecting_hunks() {
        let index = "a\nb\nc\nd\ne\n";
        let buffer = "a\nB\nc\nD\ne\n";
        let sel = find_hunk_selection(index, buffer, 1..4, true).unwrap();
        assert_eq!(sel.block_count, 2);
        let reset = compute_reset_edit(index, buffer, 1..4, true).unwrap();
        assert_eq!(apply_reset(buffer, &reset), index);
    }

    #[test]
    fn preview_hunk_reports_removed_lines_and_header() {
        let index = "fn main() {\n    old_one();\n    old_two();\n}\n";
        let buffer = "fn main() {\n    new_one();\n}\n";
        let preview = preview_hunk_at(index, buffer, 1).unwrap();
        assert_eq!(preview.new_lines, 1..2);
        assert_eq!(preview.added_count, 1);
        assert_eq!(preview.removed, vec!["    old_one();", "    old_two();"]);
        assert_eq!(preview.header, "-2,2 +2,1");
        assert!(preview_hunk_at(index, buffer, 0).is_none());
    }

    #[test]
    fn deletion_only_hunk_is_found_at_anchor_and_eof() {
        let index = "one\ntwo\nthree\n";
        let buffer = "one\ntwo\n";
        // Deleted `three` at EOF: cursor on last remaining line (line 1) finds it.
        let sel = find_hunk_selection(index, buffer, 1..2, false).unwrap();
        assert_eq!(sel.part, Part { old: 2..3, new: 2..2 });
        let reset = compute_reset_edit(index, buffer, 1..2, false).unwrap();
        assert_eq!(apply_reset(buffer, &reset), index);
    }

    #[test]
    fn stages_single_hunk_into_git_index_leaving_other_hunks_unstaged() {
        let dir = std::env::temp_dir().join(format!("dove-stage-hunk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").current_dir(&dir).args(args).output().unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        git(&["init"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);
        let base = "l0\nl1\nl2\nl3\nl4\nl5\nl6\nl7\n";
        std::fs::write(dir.join("a.txt"), base).unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-m", "init"]);

        let modified = "l0\nL1\nl2\nl3\nl4\nl5\nL6\nl7\n";
        std::fs::write(dir.join("a.txt"), modified).unwrap();

        let (index, tracked) = read_index_text(&dir, "a.txt").unwrap();
        assert!(tracked);
        let sel = find_hunk_selection(&index, modified, 1..2, false).unwrap();
        let patch = build_stage_patch(&index, modified, "a.txt", tracked, &sel.part).unwrap();
        dove_git::patch::apply_cached_patch(&dir, &patch).unwrap();

        let (index_after, _) = read_index_text(&dir, "a.txt").unwrap();
        assert_eq!(index_after, "l0\nL1\nl2\nl3\nl4\nl5\nl6\nl7\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_stage_patch_preserves_crlf_for_crlf_tracked_index() {
        let index = "a\r\nb\r\nc\r\n";
        let buffer = "a\nB\nc\n";
        let sel = find_hunk_selection(index, buffer, 1..2, false).unwrap();
        let patch = build_stage_patch(index, buffer, "crlf.txt", true, &sel.part).unwrap();
        assert!(patch.ends_with("@@ -1,3 +1,3 @@\n a\r\n-b\r\n+B\r\n c\r\n"), "CRLF patch mismatch:\n{patch:?}");
    }
}
