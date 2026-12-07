//! The work log: a run of thinking and tool calls. Open, it lists grouped
//! steps (reads with file chips, searches, edits with a preview of their
//! change, commands with a pass pill, every other tool); once the turn moves
//! on it collapses to one summary line ("Thought 4s · Worked 38s · read 3
//! files · settings.rs +14 −1 · cargo test 12 passed"). A click toggles it;
//! a click on the summary's command opens the log on that command's detail.
//!
//! A command, search, fetch, delegation or other tool step opens to its
//! detail ([`super::tool_detail`]) with a click on its row.
//!
//! An edit's preview is the first rows of its complete diff (`dove-diff`,
//! drawn as the Changes view draws its rows, without lane and headers);
//! Show full opens the Changes view on that edit.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime},
};

use dove_agents::{Item, ToolCall, ToolKind, ToolStatus};
use dove_diff::{Diff, DiffOptions, Side};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, h_flex, spinner::Spinner, text::TextView, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    AgentPanel, cards, duration_change, first_line, format_duration, format_span, span_change,
    turns::{self, Step, StepKind},
};
use crate::theme::Tokens;

/// Changed rows an edit's preview shows; the rest are in the Changes view.
const PREVIEW_ROWS: usize = 6;
/// Edited files the summary line names before "+N more".
const SUMMARY_FILES: usize = 2;
/// A preview row, and its edge bar inset above and below.
const PREVIEW_ROW_HEIGHT: f32 = 19.;
const BAR_INSET: f32 = 2.;

/// A row of an edit's preview.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum PreviewRow {
    /// A removed or an added line, numbered in its own text, with the
    /// changed parts of a line paired with one on the other side (byte
    /// ranges of `text`).
    Line { added: bool, number: SharedString, text: SharedString, emphasis: Vec<Range<usize>> },
    /// The unchanged lines between two changes.
    Fold,
}

/// An edit's change: its counts and the first rows of its complete diff.
pub(super) struct EditPreview {
    pub path: PathBuf,
    pub added: usize,
    pub removed: usize,
    /// The edit created the file.
    pub created: bool,
    pub rows: Vec<PreviewRow>,
    /// Changed rows past the preview.
    pub more: usize,
}

impl EditPreview {
    fn new(diff: &dove_agents::Diff) -> Self {
        let (rows, more, added, removed) = preview_rows(diff.old_text.as_deref().unwrap_or_default(), &diff.new_text, PREVIEW_ROWS);
        Self { path: diff.path.clone(), added, removed, created: diff.old_text.is_none(), rows, more }
    }
}

/// What identifies a tool's diff, so an update that leaves it alone keeps
/// the drawn preview.
pub(super) fn diff_key(item: &Item) -> Option<(usize, usize)> {
    match item {
        Item::Tool(ToolCall { diff: Some(diff), .. }) => Some((
            diff.old_text.as_ref().map_or(usize::MAX, String::len),
            diff.new_text.len(),
        )),
        _ => None,
    }
}

/// The preview of a tool item that has a diff.
pub(super) fn item_diff(item: &Item) -> Option<((usize, usize), EditPreview)> {
    let key = diff_key(item)?;
    match item {
        Item::Tool(ToolCall { diff: Some(diff), .. }) => Some((key, EditPreview::new(diff))),
        _ => None,
    }
}

/// The first `limit` changed rows of the change from `old` to `new`, as the
/// unified diff has them (each change's removed lines, then its added ones),
/// with a fold row between two changes; how many changed rows are left out;
/// and the lines added and removed.
pub(super) fn preview_rows(old: &str, new: &str, limit: usize) -> (Vec<PreviewRow>, usize, usize, usize) {
    let diff = Diff::new(old, new, &DiffOptions::default());
    let summary = diff.summary();
    let mut rows = Vec::new();
    let mut shown = 0;
    'blocks: for block in diff.blocks() {
        if shown == limit {
            break;
        }
        if shown > 0 {
            rows.push(PreviewRow::Fold);
        }
        for (side, lines, text) in [(Side::Old, block.old.clone(), old), (Side::New, block.new.clone(), new)] {
            for line in lines {
                if shown == limit {
                    break 'blocks;
                }
                let emphasis = block
                    .pair_of(side, line)
                    .map(|pair| {
                        let emphasis = diff.emphasis(old, new, &pair);
                        if side == Side::Old { emphasis.old } else { emphasis.new }
                    })
                    .unwrap_or_default();
                rows.push(PreviewRow::Line {
                    added: side == Side::New,
                    number: (line + 1).to_string().into(),
                    text: diff.lines(side).line(text, line).to_string().into(),
                    emphasis,
                });
                shown += 1;
            }
        }
    }
    let more = (summary.added + summary.removed).saturating_sub(shown);
    (rows, more, summary.added, summary.removed)
}

/// Tests passed and failed, read from a command's output (cargo, jest,
/// pytest, go test summaries).
pub(super) fn test_counts(output: &str) -> Option<(u32, u32)> {
    let words: Vec<&str> = output
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '(' | ')'))
        .filter(|word| !word.is_empty())
        .collect();
    let mut passed = None;
    let mut failed = None;
    for pair in words.windows(2) {
        let Ok(count) = pair[0].parse::<u32>() else { continue };
        match pair[1].trim_end_matches('.') {
            "passed" => passed = Some(passed.map_or(count, |seen: u32| seen.max(count))),
            "failed" => failed = Some(failed.map_or(count, |seen: u32| seen.max(count))),
            _ => {}
        }
    }
    (passed.is_some() || failed.is_some()).then(|| (passed.unwrap_or(0), failed.unwrap_or(0)))
}

/// A finished command's test counts, read once per change of the item (a
/// tool's output runs to hundreds of KB; the work log draws every frame).
pub(super) fn item_tests(item: &Item) -> Option<(u32, u32)> {
    match item {
        Item::Tool(call) if !matches!(call.status, ToolStatus::Pending | ToolStatus::Running) => test_counts(&call.output),
        _ => None,
    }
}

/// A command's first line, whole (its element cuts it to fit).
fn command_of(call: &ToolCall) -> SharedString {
    SharedString::from(first_line(&super::tool_detail::command_text(call)).to_owned())
}

/// The paths a tool acted on.
fn paths_of(call: &ToolCall) -> Vec<PathBuf> {
    match &call.diff {
        Some(diff) => vec![diff.path.clone()],
        None => call.locations.clone(),
    }
}

/// Times of a work log: how long it worked and how long each thought took.
struct Clock {
    worked: Duration,
    /// `worked` runs on (the turn is live).
    running: bool,
}

impl AgentPanel {
    /// Item `ix`'s test counts, as its row cached them.
    fn row_tests(&self, ix: usize) -> Option<(u32, u32)> {
        self.rows.get(ix).and_then(|row| row.tests)
    }

    /// How long item `ix` took: a tool's own duration (or its time so far),
    /// else until the next item arrived (or now while `live`).
    fn item_span(&self, ix: usize, times: &[SystemTime], live: bool, cx: &App) -> Duration {
        let Some(session) = &self.session else { return Duration::ZERO };
        let session = session.read(cx);
        if let Some(Item::Tool(call)) = session.items().get(ix)
            && let Some(elapsed) = session.tool_elapsed(&call.id)
        {
            return elapsed;
        }
        let Some(start) = times.get(ix) else { return Duration::ZERO };
        match times.get(ix + 1) {
            Some(next) => next.duration_since(*start).unwrap_or_default(),
            None if live => start.elapsed().unwrap_or_default(),
            None => Duration::ZERO,
        }
    }

    /// Whether [`Self::item_span`] of item `ix` runs on with the clock.
    fn item_span_runs(&self, ix: usize, times: &[SystemTime], live: bool, cx: &App) -> bool {
        let Some(session) = &self.session else { return false };
        let session = session.read(cx);
        let own = matches!(session.items().get(ix), Some(Item::Tool(call)) if session.tool_elapsed(&call.id).is_some());
        live && !own && ix < times.len() && times.get(ix + 1).is_none()
    }

    fn clock(&self, range: &Range<usize>, live: bool, cx: &App) -> Clock {
        let Some(session) = &self.session else {
            return Clock { worked: Duration::ZERO, running: false };
        };
        let times = session.read(cx).times();
        let Some(start) = times.get(range.start) else {
            return Clock { worked: Duration::ZERO, running: false };
        };
        let worked = if live {
            start.elapsed().unwrap_or_default()
        } else if let Some(next) = times.get(range.end) {
            next.duration_since(*start).unwrap_or_default()
        } else {
            // The turn's last run: until its last item ended.
            range
                .clone()
                .map(|ix| {
                    times[ix].duration_since(*start).unwrap_or_default() + self.item_span(ix, times, false, cx)
                })
                .max()
                .unwrap_or_default()
        };
        Clock { worked, running: live }
    }

    /// A work log: its summary line, or its header and steps when open.
    pub(super) fn render_work(
        &self,
        range: Range<usize>,
        live: bool,
        t: &Tokens,
        _: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(session) = self.session.clone() else {
            return div().into_any_element();
        };
        let open = self.work_open.get(&range.start).copied().unwrap_or(live);
        let steps = turns::steps(&self.shapes, range.clone());
        let clock = self.clock(&range, live, cx);
        if clock.running && open {
            self.clock_drawn(span_change(clock.worked));
        }
        let start = range.start;
        if !open {
            return self.render_work_summary(&steps, &clock, start, t, cx);
        }
        let session = session.read(cx);
        let items = session.items();
        let times = session.times();
        let changed: Vec<PathBuf> = {
            let mut paths: Vec<PathBuf> = Vec::new();
            for step in steps.iter().filter(|step| step.kind == StepKind::Edit) {
                for &ix in &step.items {
                    if let Some(Item::Tool(call)) = items.get(ix) {
                        for path in paths_of(call) {
                            if !paths.contains(&path) {
                                paths.push(path);
                            }
                        }
                    }
                }
            }
            paths
        };
        let tool_steps = steps.iter().filter(|step| step.kind != StepKind::Thought).count();
        let mut meta = Vec::new();
        if tool_steps > 0 {
            meta.push(plural(tool_steps, "step", "steps"));
        }
        if !changed.is_empty() {
            meta.push(plural(changed.len(), "file changed", "files changed"));
        }
        let verb = if live { "Working" } else { "Worked" };
        let header = h_flex()
            .id(ElementId::NamedInteger("agent-work".into(), start as u64))
            .gap(px(7.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_work(start, true, cx)))
            .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_secondary)
                    .child(SharedString::from(format!("{verb} {}", format_span(clock.worked)))),
            )
            .when(!meta.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("· {}", meta.join(" · ")))),
                )
            });
        let approval_tool = session.approval().and_then(|approval| approval.tool.clone());
        let rows = steps.iter().map(|step| {
            let needs_you = step.items.iter().any(|ix| {
                matches!(items.get(*ix), Some(Item::Tool(call)) if approval_tool.as_ref() == Some(&call.id))
            });
            let dropped = step.kind != StepKind::Thought && step.items.iter().all(|ix| self.guard_places.dropped.contains(ix));
            let row = if dropped {
                render_dropped_step(step, items, t)
            } else {
                self.render_step(step, items, times, live, needs_you, t, cx)
            };
            let firings: Vec<usize> = self.guard_places.of_step(&step.items).collect();
            match self.render_guard_chips(&firings, t, cx) {
                Some(chips) => v_flex().w_full().gap(px(6.)).child(row).child(div().pl(px(21.)).child(chips)).into_any_element(),
                None => row,
            }
        });
        v_flex()
            .w_full()
            .gap(px(9.))
            .child(header)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(9.))
                    .pl(px(12.))
                    .py(px(2.))
                    .border_l_1()
                    .border_color(t.border_strong)
                    .children(rows),
            )
            .into_any_element()
    }

    /// The collapsed work log: one line of what it amounted to.
    fn render_work_summary(&self, steps: &[Step], clock: &Clock, start: usize, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let session = session.read(cx);
        let items = session.items();
        let times = session.times();
        let muted = |text: SharedString| div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(text);
        let dot = || muted(SharedString::new_static("·"));
        let mut line = h_flex()
            .id(ElementId::NamedInteger("agent-work".into(), start as u64))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap(px(7.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_work(start, false, cx)))
            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.line_number));

        let thought: Duration = steps
            .iter()
            .filter(|step| step.kind == StepKind::Thought)
            .flat_map(|step| step.items.iter())
            .map(|ix| self.item_span(*ix, times, false, cx))
            .sum();
        let thought_only = steps.iter().all(|step| step.kind == StepKind::Thought);
        if !steps.iter().all(|step| step.kind != StepKind::Thought) {
            line = line
                .child(Icon::new(IconName::Sparkles).size(px(12.)).text_color(t.line_number))
                .child(muted(format!("Thought {}", format_span(thought)).into()));
            if !thought_only {
                line = line.child(dot());
            }
        }
        if thought_only {
            return line.into_any_element();
        }
        if clock.running {
            self.clock_drawn(span_change(clock.worked));
        }
        line = line.child(
            div()
                .flex_none()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_secondary)
                .child(SharedString::from(format!("Worked {}", format_span(clock.worked)))),
        );

        let calls = || {
            steps
                .iter()
                .flat_map(|step| step.items.iter().map(move |ix| (step.kind, *ix)))
                .filter_map(|(kind, ix)| match items.get(ix) {
                    Some(Item::Tool(call)) => Some((kind, call)),
                    _ => None,
                })
        };
        let mut reads: Vec<&Path> = Vec::new();
        for (kind, call) in calls() {
            if kind == StepKind::Read {
                for path in &call.locations {
                    if !reads.contains(&path.as_path()) {
                        reads.push(path);
                    }
                }
            }
        }
        if !reads.is_empty() {
            line = line.child(muted(format!("· read {}", plural(reads.len(), "file", "files")).into()));
        }
        let searches = calls().filter(|(kind, _)| *kind == StepKind::Search).count();
        if searches > 0 {
            line = line.child(muted(format!("· {}", plural(searches, "search", "searches")).into()));
        }
        // Edited files with their counts (the previews'), summed per file.
        let mut edits: Vec<(PathBuf, usize, usize)> = Vec::new();
        let edit_items = steps.iter().filter(|step| step.kind == StepKind::Edit).flat_map(|step| step.items.iter().copied());
        for ix in edit_items {
            let (Some(Item::Tool(call)), Some(preview)) = (items.get(ix), self.rows.get(ix).and_then(|row| row.diff.as_ref())) else {
                continue;
            };
            if call.status == ToolStatus::Failed || self.guard_places.dropped.contains(&ix) {
                continue;
            }
            match edits.iter_mut().find(|(path, _, _)| *path == preview.path) {
                Some(entry) => {
                    entry.1 += preview.added;
                    entry.2 += preview.removed;
                }
                None => edits.push((preview.path.clone(), preview.added, preview.removed)),
            }
        }
        for (path, added, removed) in edits.iter().take(SUMMARY_FILES) {
            line = line
                .child(dot())
                .child(cards::file_chip(path, None, t))
                .child(cards::counts(*added, *removed, t));
        }
        if edits.len() > SUMMARY_FILES {
            line = line.child(muted(format!("+{} more", edits.len() - SUMMARY_FILES).into()));
        }
        let last_run = steps
            .iter()
            .filter(|step| step.kind == StepKind::Run)
            .flat_map(|step| step.items.iter().copied())
            .filter_map(|ix| match items.get(ix) {
                Some(Item::Tool(call)) => Some((ix, call)),
                _ => None,
            })
            .next_back();
        if let Some((ix, call)) = last_run {
            let hover = t.text;
            line = line
                .child(dot())
                .child(
                    mono(command_of(call), t)
                        .id(ElementId::NamedInteger("agent-summary-command".into(), ix as u64))
                        .hover(move |this| this.text_color(hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.reveal_call(start, ix, cx);
                        })),
                )
                .children(run_pill(call.status, self.row_tests(ix), t));
        }
        if let Some((_, call)) = calls().rfind(|(kind, _)| matches!(kind, StepKind::Other | StepKind::Fetch | StepKind::Task))
        {
            let (name, rest) = split_title(call);
            line = line
                .child(dot())
                .child(Icon::new(other_icon(call)).size(px(12.)).text_color(t.text_muted))
                .child(mono(name, t))
                .when(!rest.is_empty(), |this| this.child(muted(rest)));
        }
        let guarded = steps.iter().map(|step| self.guard_places.of_step(&step.items).count()).sum::<usize>();
        if guarded > 0 {
            line = line.child(dot()).child(
                h_flex()
                    .flex_none()
                    .gap(px(4.))
                    .child(Icon::new(IconName::ShieldCheck).size(px(12.)).text_color(t.text_muted))
                    .child(muted(plural(guarded, "guard fired", "guards fired").into())),
            );
        }
        line.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_step(
        &self,
        step: &Step,
        items: &[Item],
        times: &[SystemTime],
        live: bool,
        needs_you: bool,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let first = step.items[0];
        let calls: Vec<&ToolCall> = step
            .items
            .iter()
            .filter_map(|ix| match items.get(*ix) {
                Some(Item::Tool(call)) => Some(call),
                _ => None,
            })
            .collect();
        let running = calls
            .iter()
            .any(|call| matches!(call.status, ToolStatus::Pending | ToolStatus::Running));
        let failed = calls.iter().any(|call| call.status == ToolStatus::Failed);
        let elapsed: Duration = step.items.iter().map(|ix| self.item_span(*ix, times, live, cx)).sum();
        let verb = |text: &'static str| {
            div()
                .flex_none()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(text)
        };
        let icon = |name: IconName| Icon::new(name).size(px(13.)).text_color(t.text_muted);
        let trailing: AnyElement = if needs_you {
            cards::pill("needs you", t.warning, t).into_any_element()
        } else if running {
            Spinner::new().xsmall().color(t.accent).into_any_element()
        } else if failed && step.kind != StepKind::Run {
            cards::pill("failed", t.danger, t).into_any_element()
        } else {
            if step.items.iter().any(|ix| self.item_span_runs(*ix, times, live, cx)) {
                self.clock_drawn(duration_change(elapsed));
            }
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(format_duration(elapsed))
                .into_any_element()
        };
        let row = h_flex().w_full().min_w_0().gap(px(8.));
        match step.kind {
            StepKind::Thought => {
                let open = self.thought_open.contains(&first);
                let text = match items.get(first) {
                    Some(Item::Thinking { text, .. }) => super::clip(first_line(text), 90),
                    _ => SharedString::default(),
                };
                let hover = t.text_secondary;
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(
                        row.id(ElementId::NamedInteger("agent-thought".into(), first as u64))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if !this.thought_open.remove(&first) {
                                    this.thought_open.insert(first);
                                }
                                this.remeasure_item(first, cx);
                                cx.notify();
                            }))
                            .child(icon(IconName::Sparkles))
                            .child(verb("Thought"))
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(12.))
                                    .text_color(t.text_muted)
                                    .hover(move |this| this.text_color(hover))
                                    .when(!open, |this| this.child(text)),
                            )
                            .child(div().flex_1())
                            .child(trailing),
                    )
                    .when(open, |this| {
                        this.when_some(self.rows.get(first).and_then(|row| row.thought.clone()), |this, state| {
                            this.child(
                                div()
                                    .pl(px(21.))
                                    .text_size(px(12.5))
                                    .line_height(px(19.))
                                    .text_color(t.text_muted)
                                    .child(TextView::new(&state).selectable(true)),
                            )
                        })
                    })
                    .into_any_element()
            }
            StepKind::Read => {
                let mut paths: Vec<&PathBuf> = Vec::new();
                for call in &calls {
                    for path in &call.locations {
                        if !paths.contains(&path) {
                            paths.push(path);
                        }
                    }
                }
                let chips = paths.into_iter().enumerate().map(|(ix, path)| {
                    let target = path.clone();
                    cards::file_chip(path, None, t)
                        .id(ElementId::NamedInteger("agent-read-chip".into(), ((first as u64) << 8) | ix as u64))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_path(&target, window, cx)))
                });
                row.child(icon(IconName::Eye))
                    .child(verb("Read"))
                    .child(h_flex().min_w_0().overflow_hidden().gap(px(6.)).children(chips))
                    .child(div().flex_1())
                    .child(trailing)
                    .into_any_element()
            }
            StepKind::Search => {
                let Some(call) = calls.first() else {
                    return div().into_any_element();
                };
                let title = super::clip(first_line(&call.title), 70);
                let row = row
                    .child(icon(IconName::Search))
                    .child(verb("Searched"))
                    .child(mono(title, t))
                    .child(div().flex_1())
                    .child(trailing);
                self.expandable_step(first, call, row, t, cx)
            }
            StepKind::Edit => self.render_edit_step(first, calls.first().copied(), live, trailing, t, cx),
            StepKind::Run => {
                let Some(call) = calls.first() else {
                    return div().into_any_element();
                };
                let tests = step
                    .items
                    .iter()
                    .copied()
                    .find(|ix| matches!(items.get(*ix), Some(Item::Tool(_))))
                    .and_then(|ix| self.row_tests(ix));
                let row = row
                    .child(icon(IconName::SquareTerminal))
                    .child(verb("Ran"))
                    .child(self.command_line(first, call, t))
                    .child(div().flex_1())
                    .children(run_pill(call.status, tests, t))
                    .child(trailing);
                self.expandable_step(first, call, row, t, cx)
            }
            StepKind::Briefing => {
                // `<flock-briefing>` / `<system-reminder>`, then its first line.
                let (verb_label, line) = match items.get(first) {
                    Some(Item::User { text, .. }) => {
                        let label = if text.trim_start().starts_with("<flock-briefing>") {
                            "Messages"
                        } else {
                            "Reminder"
                        };
                        let line = text
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty() && !line.starts_with('<'))
                            .unwrap_or_default();
                        (label, super::clip(line, 90))
                    }
                    _ => ("Messages", SharedString::default()),
                };
                row.child(icon(IconName::MessageSquare))
                    .child(verb(verb_label))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(line),
                    )
                    .into_any_element()
            }
            StepKind::Fetch | StepKind::Task | StepKind::Other => {
                let Some(call) = calls.first() else {
                    return div().into_any_element();
                };
                let (name, rest) = split_title(call);
                let label = match step.kind {
                    StepKind::Fetch => "Fetched",
                    StepKind::Task => "Delegated",
                    _ => "",
                };
                // A browser call of a session still open: its live view.
                let browser = calls.iter().find(|call| crate::browser_live::has_call(&call.id, cx)).map(|call| call.id.clone());
                let show_hover = t.text;
                let row = row
                    .child(icon(other_icon(call)))
                    .when(!label.is_empty(), |this| this.child(verb(label)))
                    .child(mono(name, t))
                    .when(!rest.is_empty(), |this| {
                        this.child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(rest),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(browser, |this, call_id| {
                        this.child(
                            h_flex()
                                .id(ElementId::NamedInteger("agent-show-browser".into(), first as u64))
                                .flex_none()
                                .gap(px(5.))
                                .text_size(px(12.))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .hover(move |this| this.text_color(show_hover))
                                .child(Icon::new(IconName::AppWindow).size(px(12.)))
                                .child("Show browser")
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    crate::browser_live::show_call(&call_id, cx);
                                }),
                        )
                    })
                    .child(trailing);
                self.expandable_step(first, call, row, t, cx)
            }
        }
    }

    /// An edit step: the file, its counts and a chevron; under it, the
    /// change's preview while open.
    fn render_edit_step(
        &self,
        ix: usize,
        call: Option<&ToolCall>,
        live: bool,
        trailing: AnyElement,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(call) = call else {
            return div().into_any_element();
        };
        let diff = self.rows.get(ix).and_then(|row| row.diff.clone());
        let verb = match (call.kind, diff.as_deref()) {
            (ToolKind::Delete, _) => "Deleted",
            (ToolKind::Move, _) => "Moved",
            (_, Some(view)) if view.created => "Created",
            _ => "Edited",
        };
        let path = diff
            .as_ref()
            .map(|view| view.path.clone())
            .or_else(|| call.locations.first().cloned());
        let open = diff.is_some() && self.diff_open.get(&ix).copied().unwrap_or(live);
        let running = matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
        let target = path.clone();
        let header = h_flex()
            .id(ElementId::NamedInteger("agent-edit".into(), ix as u64))
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .when(diff.is_some(), |this| {
                this.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let open = this.diff_open.get(&ix).copied().unwrap_or(live);
                    this.diff_open.insert(ix, !open);
                    this.remeasure_item(ix, cx);
                    cx.notify();
                }))
            })
            .child(Icon::new(IconName::FileCode).size(px(13.)).text_color(t.text_muted))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(verb),
            )
            .when_some(path, |this, path| {
                this.child(
                    cards::file_chip(&path, None, t)
                        .id(ElementId::NamedInteger("agent-edit-chip".into(), ix as u64))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if let Some(target) = &target {
                                this.open_path(target, window, cx);
                            }
                        })),
                )
            })
            .when_some(diff.as_ref(), |this, view| this.child(cards::counts(view.added, view.removed, t)))
            .child(div().flex_1())
            .when(running || diff.is_none(), |this| this.child(trailing))
            .when(diff.is_some() && !running, |this| {
                this.child(
                    Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                        .size(px(12.))
                        .text_color(t.text_muted),
                )
            });
        let body = open.then(|| diff.map(|preview| self.render_preview(ix, &preview, t, cx))).flatten();
        v_flex().w_full().gap(px(6.)).child(header).children(body).into_any_element()
    }

    /// The first rows of an edit's change, tinted and barred as the
    /// Changes view draws them, and Show full, which opens it there.
    fn render_preview(&self, ix: usize, preview: &Rc<EditPreview>, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let rows = preview.rows.iter().map(|row| match row {
            PreviewRow::Fold => div()
                .h(px(PREVIEW_ROW_HEIGHT))
                .pl(px(40.))
                .text_color(t.line_number)
                .child("⋯")
                .into_any_element(),
            PreviewRow::Line { added, number, text, emphasis } => {
                let color = if *added { t.git_added } else { t.git_deleted };
                let marks = emphasis.iter().map(|range| {
                    (range.clone(), HighlightStyle { background_color: Some(color.opacity(if *added { 0.30 } else { 0.32 })), ..Default::default() })
                });
                h_flex()
                    .w_full()
                    .h(px(PREVIEW_ROW_HEIGHT))
                    .bg(color.opacity(0.10))
                    .child(div().flex_none().w(px(30.)).pr(px(6.)).text_right().text_color(t.line_number).child(number.clone()))
                    .child(div().flex_none().w(px(3.)).h(px(PREVIEW_ROW_HEIGHT - 2. * BAR_INSET)).rounded(px(1.5)).bg(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .pl(px(7.))
                            .pr(px(10.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(t.text)
                            .child(StyledText::new(text.clone()).with_highlights(marks)),
                    )
                    .into_any_element()
            }
        });
        let hover = t.text;
        let more = (preview.more > 0).then(|| plural(preview.more, "more changed line", "more changed lines"));
        v_flex()
            .w_full()
            .pl(px(21.))
            .child(
                v_flex()
                    .w_full()
                    .py(px(4.))
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(t.well_bg)
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .children(rows)
                    .child(
                        h_flex()
                            .h(px(22.))
                            .pl(px(10.))
                            .gap(px(6.))
                            .font_family(t.ui_font.clone())
                            .text_size(px(11.5))
                            .child(
                                h_flex()
                                    .id(ElementId::NamedInteger("agent-diff-full".into(), ix as u64))
                                    .gap(px(5.))
                                    .text_color(t.text_secondary)
                                    .cursor_pointer()
                                    .hover(move |this| this.text_color(hover))
                                    .child(Icon::new(IconName::FileDiff).size(px(12.)))
                                    .child("Show full")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.show_edit(ix, window, cx))),
                            )
                            .children(more.map(|more| div().text_color(t.text_muted).child(format!("· {more}")))),
                    ),
            )
            .into_any_element()
    }

    /// The Changes view on the edit at item `ix` alone, complete.
    fn show_edit(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let Some(number) = crate::changes::edit_number(session.read(cx), ix) else { return };
        let workspace = self.deps.workspace.clone();
        let span = crate::changes::Span::Edits { first: number, last: number };
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_changes(session, crate::changes::Who::Lead, span, window, cx));
        });
    }
}

/// A step a guard's rewind dropped: what the agent was about to do, struck
/// through, and that it never ran.
fn render_dropped_step(step: &Step, items: &[Item], t: &Tokens) -> AnyElement {
    let title: SharedString = step
        .items
        .iter()
        .find_map(|ix| match items.get(*ix) {
            Some(Item::Tool(call)) => Some(super::clip(first_line(&call.title), 70)),
            _ => None,
        })
        .unwrap_or_default();
    h_flex()
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .child(Icon::new(IconName::Undo2).size(px(13.)).text_color(t.text_muted))
        .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child("Dropped"))
        .child(mono(title, t).line_through().text_color(t.text_muted))
        .child(div().flex_1())
        .child(cards::pill("never ran", t.text_muted, t))
        .into_any_element()
}

/// `1 file`, `3 files`.
fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 { format!("1 {one}") } else { format!("{count} {many}") }
}

fn mono(text: SharedString, t: &Tokens) -> Div {
    div()
        .flex_none()
        .max_w(px(320.))
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .font_family(t.mono_font.clone())
        .text_size(px(12.))
        .text_color(t.text_secondary)
        .child(text)
}

/// A command's pass or fail pill, from its status and test counts.
fn run_pill(status: ToolStatus, tests: Option<(u32, u32)>, t: &Tokens) -> Option<Div> {
    match (status, tests) {
        (ToolStatus::Pending | ToolStatus::Running, _) => None,
        (_, Some((_, failed))) if failed > 0 => Some(cards::pill(format!("{failed} failed"), t.danger, t)),
        (ToolStatus::Failed, _) => Some(cards::pill("failed", t.danger, t)),
        (_, Some((passed, _))) => Some(cards::pill(format!("{passed} passed"), t.git_added, t)),
        _ => None,
    }
}

/// A tool's name (its title's first word) and the rest of its title.
fn split_title(call: &ToolCall) -> (SharedString, SharedString) {
    let title = first_line(&call.title);
    match title.split_once(' ') {
        Some((name, rest)) => (SharedString::from(name.to_string()), super::clip(rest.trim(), 60)),
        None => (SharedString::from(title.to_string()), SharedString::default()),
    }
}

fn other_icon(call: &ToolCall) -> IconName {
    match call.kind {
        ToolKind::Fetch => IconName::Globe,
        ToolKind::Task => IconName::Users,
        _ => {
            let name = first_line(&call.title).split(' ').next().unwrap_or_default().to_ascii_lowercase();
            if name.contains("screenshot") || name.contains("image") {
                IconName::Image
            } else {
                IconName::Wrench
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn shown(rows: &[PreviewRow]) -> Vec<(bool, &str, &str)> {
        rows.iter()
            .map(|row| match row {
                PreviewRow::Line { added, number, text, .. } => (*added, number.as_ref(), text.as_ref()),
                PreviewRow::Fold => (false, "", "⋯"),
            })
            .collect()
    }

    #[test]
    fn a_preview_is_the_first_changed_rows_with_folds_between_changes() {
        let (rows, more, added, removed) = preview_rows("", "a\nb\n", 6);
        assert_eq!((more, added, removed), (0, 2, 0));
        assert_eq!(shown(&rows), vec![(true, "1", "a"), (true, "2", "b")]);
        let (rows, more, added, removed) = preview_rows("a\nb\nc\nd\ne\n", "A\nb\nc\nd\nE\n", 3);
        assert_eq!((more, added, removed), (1, 2, 2));
        assert_eq!(shown(&rows), vec![(false, "1", "a"), (true, "1", "A"), (false, "", "⋯"), (false, "5", "e")]);
    }

    #[test]
    fn a_paired_line_marks_the_words_that_changed() {
        let (rows, ..) = preview_rows("let x = 1;\n", "let x = 2;\n", 6);
        let emphasis: Vec<&[Range<usize>]> = rows
            .iter()
            .filter_map(|row| match row {
                PreviewRow::Line { emphasis, .. } => Some(emphasis.as_slice()),
                PreviewRow::Fold => None,
            })
            .collect();
        assert_eq!(emphasis, [std::slice::from_ref(&(8..9)); 2]);
    }

    #[test]
    fn test_summaries_become_pills() {
        assert_eq!(test_counts("test result: ok. 12 passed; 0 failed; 0 ignored"), Some((12, 0)));
        assert_eq!(test_counts("Tests:       1 failed, 41 passed, 42 total"), Some((41, 1)));
        assert_eq!(test_counts("===== 7 passed in 0.12s ====="), Some((7, 0)));
        assert_eq!(test_counts("Compiling dove v0.1.0"), None);
    }
}
