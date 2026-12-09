//! An edit: "Edited  gutter.rs  +4 −1  1.1s" ("Editing" with its diff
//! growing under it while it runs, frame 200352); opened, the change itself
//! (removed lines in red, added in green, a few at a time), "Show full"
//! and, while the change waits for you, Undo and Keep ("An edit, opened").

use std::path::PathBuf;

use dove_agents::{ToolCall, ToolCard, ToolKind};
use dove_diff::{Diff, DiffOptions};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, call_counts, count, group_end, paths_of, writes};
use crate::{
    changes::ChangeSet,
    kit::{Btn, Control as _},
    panes::agents_panel::task_view::TaskView,
    theme::with_alpha,
};

/// The diff lines an opened edit shows; "Show full" has the rest.
const ROWS: usize = 12;

pub(super) struct Edit;

impl Kind for Edit {
    fn id(&self) -> &'static str {
        "edit"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
    }

    fn step(&self, call: &ToolCall, mut step: Step) -> Step {
        let running = step.end == End::Running;
        if !matches!(step.end, End::Failed(_) | End::NeverRan) {
            step.counts = call_counts(call);
        }
        let has_change =
            call.diff.is_some() || matches!(&call.card, Some(ToolCard::Edit(card)) if card.files.iter().any(|file| !file.hunks.is_empty()));
        step.opens = has_change && !running;
        step.shows_body = has_change && running;
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        let t = body.t;
        let mut rows = diff_rows(call);
        if rows.is_empty() {
            return None;
        }
        let first_line = rows.iter().find_map(|row| row.line).unwrap_or(1);
        rows.truncate(ROWS);
        dedent(&mut rows);
        let lines = rows.into_iter().map(|row| {
            let (sign, color, text) = if row.added { ("+", t.green, t.text) } else { ("−", t.red, t.removed_text) };
            h_flex()
                .w_full()
                .h(px(18.))
                .bg(with_alpha(color, 0x1a))
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .child(div().flex_none().w(px(14.)).flex().justify_center().text_color(color).child(sign))
                .child(div().min_w_0().flex_1().overflow_hidden().whitespace_nowrap().text_color(text).child(SharedString::from(row.text)))
        });
        let diff = v_flex().w_full().rounded(px(6.)).bg(t.shade(0x47)).overflow_hidden().children(lines);
        let mut column = v_flex().w_full().gap(px(5.)).child(diff);
        if step.end != End::Running
            && let Some(path) = paths_of(call).into_iter().next()
        {
            column = column.child(actions(path, first_line, body, cx));
        }
        Some(column.into_any_element())
    }

    fn group(&self, calls: &[&ToolCall], steps: &[&Step]) -> GroupLine {
        let mut files: Vec<PathBuf> = Vec::new();
        for path in calls.iter().flat_map(|call| paths_of(call)) {
            if !files.contains(&path) {
                files.push(path);
            }
        }
        let counts = steps.iter().try_fold((0, 0), |(added, removed), step| step.counts.map(|(a, r)| (added + a, removed + r)));
        GroupLine {
            icon: IconName::FileCode,
            verb: if calls.iter().all(|call| writes(call)) { "Wrote" } else { "Edited" }.into(),
            object: Object::Note(count(files.len(), "file", "files").into()),
            counts,
            end: group_end(steps),
        }
    }
}

/// A line of an edit's diff: added or removed, its text, and (added) its
/// 1-based line in the new text.
#[derive(Debug, PartialEq)]
pub(in crate::panes::agents_panel) struct DiffRow {
    pub added: bool,
    pub text: String,
    pub line: Option<u32>,
}

/// An edit's changed lines, each block's removed lines before its added
/// ones: from its diff, else (read back) its card's hunks.
pub(in crate::panes::agents_panel) fn diff_rows(call: &ToolCall) -> Vec<DiffRow> {
    let mut rows = Vec::new();
    if let Some(change) = &call.diff {
        let old = change.old_text.as_deref().unwrap_or_default();
        let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (old.lines().collect(), change.new_text.lines().collect());
        let diff = Diff::new(old, &change.new_text, &DiffOptions::default());
        for block in diff.blocks() {
            rows.extend(block.old.clone().map(|ix| DiffRow {
                added: false,
                text: old_lines.get(ix).copied().unwrap_or_default().to_string(),
                line: None,
            }));
            rows.extend(block.new.clone().map(|ix| DiffRow {
                added: true,
                text: new_lines.get(ix).copied().unwrap_or_default().to_string(),
                line: Some(ix as u32 + 1),
            }));
        }
        return rows;
    }
    if let Some(ToolCard::Edit(card)) = &call.card {
        for hunk in card.files.iter().flat_map(|file| &file.hunks) {
            rows.extend(hunk.removed.iter().map(|text| DiffRow { added: false, text: text.clone(), line: None }));
            rows.extend(hunk.added.iter().map(|text| DiffRow { added: true, text: text.clone(), line: None }));
        }
    }
    rows
}

/// Take the indent every non-blank row shares off them all, so a change deep
/// in a function reads from its own margin in a narrow panel.
pub(in crate::panes::agents_panel) fn dedent(rows: &mut [DiffRow]) {
    let indent = |text: &str| text.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let Some(common) = rows.iter().filter(|row| !row.text.trim().is_empty()).map(|row| indent(&row.text)).min() else { return };
    if common == 0 {
        return;
    }
    for row in rows {
        // Each leading character is one byte (a space or a tab).
        let cut = indent(&row.text).min(common);
        row.text.replace_range(..cut, "");
    }
}

/// "Show full", and Undo and Keep while the change waits for you.
fn actions(path: PathBuf, line: u32, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let pending = crate::changes::sessions::existing(&body.view.session, cx).and_then(|set| {
        set.read(cx).files().iter().find(|file| file.new_path.as_deref() == Some(path.as_path())).map(|file| (set.clone(), file.id))
    });
    let open = path.clone();
    let mut row = h_flex()
        .w_full()
        .h(px(23.))
        .gap(px(6.))
        .child(
            div()
                .id(body.at.id("edit-full"))
                .control(accesskit::Role::Link, "Show the full change", t)
                .text_size(px(11.5))
                .text_color(t.blue)
                .cursor_pointer()
                .hover(|this| this.underline())
                .child("Show full")
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_file_at(open.clone(), line, window, cx))),
        )
        .child(div().flex_1());
    if let Some((set, file)) = pending {
        let keep = set.clone();
        row = row.child(Btn::new(body.at.id("edit-undo"), "Undo").on_click(move |_, window, cx| undo(&set, file, window, cx))).child(
            Btn::new(body.at.id("edit-keep"), "Keep").primary().on_click(move |_, _, cx| {
                keep.update(cx, |set, cx| set.keep(Some(file), cx)).detach();
            }),
        );
    }
    row.into_any_element()
}

/// Put file `file` of `set` back as it was before the agent changed it.
fn undo(set: &Entity<ChangeSet>, file: crate::changes::FileId, window: &mut Window, cx: &mut App) {
    let plan = set.read(cx).plan_undo(Some(file), cx);
    let set = set.clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(plan) = plan.await else { return };
            if let Ok(undone) = cx.update(|_, cx| set.update(cx, |set, cx| set.undo(Some(file), plan, cx))) {
                undone.await.ok();
            }
        })
        .detach();
}
