//! An edit: "Edited  gutter.rs  +4 −1  1.1s" ("Editing" with its diff
//! growing under it while it runs, frame 200352); opened, the change itself
//! (removed lines in red, added in green, a few at a time), "Show full"
//! and, while the change waits for you, Undo and Keep ("An edit, opened").

use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{ToolCall, ToolCard, ToolKind};
use dove_diff::{Diff, DiffOptions};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::{Body, End, GroupLine, Kind, Object, Step, call_counts, count, group_end, paths_of, writes};
use crate::{
    changes::ChangeSet,
    kit::{Btn, Control as _, SelectableStyledText},
    panes::agents_panel::task_view::TaskView,
    theme::with_alpha,
};

/// The diff lines an opened edit shows; "Show full" has the rest.
const ROWS: usize = 12;
/// Maximum bytes shown for a single preview row (wide minified/TSV lines).
const MAX_PREVIEW_LINE_BYTES: usize = 512;
/// Maximum time spent diffing an edit preview on the UI thread.
const PREVIEW_DIFF_DEADLINE: Duration = Duration::from_millis(200);
/// Maximum cached edit previews per thread before clearing.
const PREVIEW_CACHE_CAP: usize = 1024;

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
            if call.diff.is_some() {
                step.range = cached_preview(call).first_range;
            }
        }
        let has_change =
            call.diff.is_some() || matches!(&call.card, Some(ToolCard::Edit(card)) if card.files.iter().any(|file| !file.hunks.is_empty()));
        step.opens = has_change && !running;
        step.shows_body = has_change && running;
        step
    }

    fn body(&self, call: &ToolCall, step: &Step, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
        if matches!(step.end, End::Failed(_)) && !call.output.trim().is_empty() {
            return None;
        }
        let t = body.t;
        let preview = cached_preview(call);
        if preview.rows.is_empty() {
            return None;
        }
        let first_line = preview.first_line;
        let first_range = preview.first_range;
        let focus = body.view.chat_focus_handle();
        let lines = preview.rows.iter().enumerate().map(|(ix, row)| {
            let (sign, color, text) = if row.added { ("+", t.green, t.text) } else { ("−", t.red, t.removed_text) };
            h_flex()
                .w_full()
                .h(px(18.))
                .bg(with_alpha(color, 0x1a))
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .child(div().flex_none().w(px(14.)).flex().justify_center().text_color(color).child(sign))
                .child(
                    div().min_w_0().flex_1().overflow_hidden().whitespace_nowrap().text_color(text).child(
                        SelectableStyledText::new(body.at.id(&format!("edit-line-{ix}")), SharedString::from(row.text.clone()))
                            .focus_handle(focus.clone()),
                    ),
                )
        });
        let diff = v_flex().w_full().rounded(px(6.)).bg(t.shade(0x47)).overflow_hidden().children(lines);
        let mut column = v_flex().w_full().gap(px(5.)).child(diff);
        if step.end != End::Running
            && let Some(path) = paths_of(call).into_iter().next()
        {
            column = column.child(actions(path, first_line, first_range, body, cx));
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
#[derive(Clone, Debug, PartialEq)]
pub(in crate::panes::agents_panel) struct DiffRow {
    pub added: bool,
    pub text: String,
    pub line: Option<u32>,
}

struct EditPreview {
    rows: Vec<DiffRow>,
    first_line: u32,
    first_range: Option<(u32, u32)>,
}

fn truncate_preview_line(line: &str) -> String {
    if line.len() <= MAX_PREVIEW_LINE_BYTES {
        return line.to_string();
    }
    let mut end = MAX_PREVIEW_LINE_BYTES;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + '…'.len_utf8());
    out.push_str(&line[..end]);
    out.push('…');
    out
}

fn sample_hash(text: &str, hasher: &mut DefaultHasher) {
    const EXACT_LIMIT: usize = 64 * 1024;
    const SAMPLE: usize = 2048;
    text.len().hash(hasher);
    let bytes = text.as_bytes();
    if bytes.len() <= EXACT_LIMIT {
        bytes.hash(hasher);
    } else {
        bytes[..SAMPLE].hash(hasher);
        let mid = bytes.len() / 2;
        bytes[mid - SAMPLE / 2..mid + SAMPLE / 2].hash(hasher);
        bytes[bytes.len() - SAMPLE..].hash(hasher);
    }
}

fn preview_cache_key(call: &ToolCall) -> (u64, u64) {
    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    call.id.hash(&mut h1);
    if let Some(change) = &call.diff {
        0u8.hash(&mut h1);
        change.path.hash(&mut h1);
        if let Some(old) = &change.old_text {
            1u8.hash(&mut h1);
            sample_hash(old, &mut h1);
        } else {
            0u8.hash(&mut h1);
        }
        sample_hash(&change.new_text, &mut h2);
    } else if let Some(ToolCard::Edit(card)) = &call.card {
        1u8.hash(&mut h1);
        card.files.len().hash(&mut h1);
        let mut hunks = 0usize;
        for file in &card.files {
            file.path.hash(&mut h1);
            file.hunks.len().hash(&mut h2);
            for hunk in &file.hunks {
                hunks += 1;
                hunk.removed.len().hash(&mut h2);
                hunk.added.len().hash(&mut h2);
                if hunks <= 4 {
                    for line in hunk.removed.iter().take(ROWS) {
                        sample_hash(line, &mut h2);
                    }
                    for line in hunk.added.iter().take(ROWS) {
                        sample_hash(line, &mut h2);
                    }
                }
            }
        }
    }
    (h1.finish(), h2.finish())
}

#[cfg(test)]
std::thread_local! {
    static PREVIEW_COMPUTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn cached_preview(call: &ToolCall) -> Arc<EditPreview> {
    std::thread_local! {
        static CACHE: RefCell<HashMap<(u64, u64), Arc<EditPreview>>> = Default::default();
    }
    let key = preview_cache_key(call);
    if let Some(hit) = CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return hit;
    }
    #[cfg(test)]
    PREVIEW_COMPUTED.with(|count| count.set(count.get() + 1));
    let preview = Arc::new(build_preview(call));
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= PREVIEW_CACHE_CAP {
            cache.clear();
        }
        cache.insert(key, preview.clone());
    });
    preview
}

fn build_preview(call: &ToolCall) -> EditPreview {
    let mut rows = Vec::with_capacity(ROWS);
    let mut first_line = None;
    let mut first_range = None;
    if let Some(change) = &call.diff {
        let old = change.old_text.as_deref().unwrap_or_default();
        let options = DiffOptions { deadline: Some(Instant::now() + PREVIEW_DIFF_DEADLINE), ..DiffOptions::default() };
        let diff = Diff::new_unpaired(old, &change.new_text, &options);
        for block in diff.blocks() {
            if rows.len() < ROWS {
                for ix in block.old.clone() {
                    if rows.len() >= ROWS {
                        break;
                    }
                    rows.push(DiffRow { added: false, text: truncate_preview_line(diff.old_lines().line(old, ix)), line: None });
                }
            }
            if first_line.is_none() && !block.new.is_empty() {
                let start = block.new.start as u32 + 1;
                let end = block.new.end as u32;
                first_line = Some(start);
                first_range = Some((start, end.max(start)));
            } else if first_line.is_none() && !block.old.is_empty() {
                first_line = Some(block.new.start as u32 + 1);
            }
            if rows.len() < ROWS {
                for ix in block.new.clone() {
                    if rows.len() >= ROWS {
                        break;
                    }
                    rows.push(DiffRow {
                        added: true,
                        text: truncate_preview_line(diff.new_lines().line(&change.new_text, ix)),
                        line: Some(ix as u32 + 1),
                    });
                }
            }
            if rows.len() >= ROWS && first_line.is_some() {
                break;
            }
        }
    } else if let Some(ToolCard::Edit(card)) = &call.card {
        'outer: for hunk in card.files.iter().flat_map(|file| &file.hunks) {
            for text in &hunk.removed {
                rows.push(DiffRow { added: false, text: truncate_preview_line(text), line: None });
                if rows.len() >= ROWS {
                    break 'outer;
                }
            }
            for text in &hunk.added {
                rows.push(DiffRow { added: true, text: truncate_preview_line(text), line: None });
                if rows.len() >= ROWS {
                    break 'outer;
                }
            }
        }
    }
    dedent(&mut rows);
    EditPreview { rows, first_line: first_line.unwrap_or(1), first_range }
}

/// An edit's changed lines, each block's removed lines before its added
/// ones: from its diff, else (read back) its card's hunks.
#[cfg(test)]
pub(in crate::panes::agents_panel) fn diff_rows(call: &ToolCall) -> Vec<DiffRow> {
    let mut rows = Vec::new();
    if let Some(change) = &call.diff {
        let old = change.old_text.as_deref().unwrap_or_default();
        let options = DiffOptions { deadline: Some(Instant::now() + PREVIEW_DIFF_DEADLINE), ..DiffOptions::default() };
        let diff = Diff::new_unpaired(old, &change.new_text, &options);
        for block in diff.blocks() {
            rows.extend(block.old.clone().map(|ix| DiffRow { added: false, text: diff.old_lines().line(old, ix).to_string(), line: None }));
            rows.extend(block.new.clone().map(|ix| DiffRow {
                added: true,
                text: diff.new_lines().line(&change.new_text, ix).to_string(),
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
fn actions(path: PathBuf, line: u32, range: Option<(u32, u32)>, body: &Body, cx: &mut Context<TaskView>) -> AnyElement {
    let t = body.t;
    let from = body.at.from;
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
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| match range {
                    Some((start, end)) => this.open_file_range_from(from, open.clone(), Some((start, end)), window, cx),
                    None => this.open_file_from(from, open.clone(), line, window, cx),
                })),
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

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn edit_preview_caches_across_frames_and_truncates_wide_lines() {
        let wide_old = format!("    {}\n", "a".repeat(50_000));
        let wide_new = format!("    {}\n", "b".repeat(50_000));
        let call = crate::changes::edits::tests::edit("cache-wide-1", "sweep.tsv", Some(&wide_old), &wide_new);
        let before = PREVIEW_COMPUTED.with(std::cell::Cell::get);
        let first = cached_preview(&call);
        for _ in 0..30 {
            let again = cached_preview(&call);
            assert!(Arc::ptr_eq(&first, &again));
        }
        assert_eq!(PREVIEW_COMPUTED.with(std::cell::Cell::get) - before, 1);
        assert_eq!(first.rows.len(), 2);
        assert_eq!(first.first_line, 1);
        assert!(first.rows[0].text.len() <= MAX_PREVIEW_LINE_BYTES + '…'.len_utf8());
        assert!(first.rows[0].text.ends_with('…'));
        assert!(first.rows[1].text.ends_with('…'));
    }
}
