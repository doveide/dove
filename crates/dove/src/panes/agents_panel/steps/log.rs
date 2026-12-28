//! A work log drawn (frame cells 1–4, 9 and 33, frame 200352's panel):
//! "⌄ ◌ Working 24s · 5 steps · 1 file changed" over a rail of its steps
//! while it works; folded once the answer comes, "› Worked 38s · read 2
//! files · 1 search" over a line of chips (the files it changed with their
//! lines, its last command with how it went); opened again, every step with
//! its time. A long log folds its steps by kind, each kind a line that
//! opens to its steps, with "Show all 41 steps" under them.

use std::{
    collections::HashSet,
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use dove_agents::{GuardFiring, Item, ItemId, ToolCall};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    At, Badge, Body, End, Facts, GroupLine, LONG, Object, Step, Tone, agents, console, group_line, groups, guard, header, icon_size, kind,
    paused_header, span_until, steps, thought, waiting_for_reply,
};
use crate::{
    agents::AgentSession,
    display_fmt::format_precise_elapsed,
    kit::{Btn, Control as _, role_icon},
    panes::{
        PaneDeps,
        agents_panel::{
            chat::{From, Row},
            task_view::{TaskView, turn_runs},
        },
    },
    theme::{Tokens, with_alpha},
};

/// Maximum lines shown inline in an expanded failed step's error box before
/// offering "Show full output →".
const FAILED_LINES: usize = 8;
/// Maximum characters kept on one inline error line before truncating.
const MAX_FAILED_LINE_CHARS: usize = 220;

/// A chip under a folded log.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::panes::agents_panel) enum Chip {
    File(PathBuf, Option<(usize, usize)>, Option<(u32, u32)>),
    Command(SharedString, Option<Badge>, End),
    /// A guard's pause, by its guard's name, and how it was answered.
    Pause(SharedString, Badge),
}

/// One row fed to `TaskView`'s virtualized [`ListState`].
///
/// Most chat rows map 1-to-1 to [`ViewRow::Chat`]. An open [`Row::Log`]
/// expands into its header, one row per visible step or kind-group inside its
/// vertical rail, and an optional footer so GPUI's `List` virtualizes
/// arbitrarily long work logs instead of laying out every step in one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::panes::agents_panel) enum ViewRow {
    Chat(usize),
    LogHeader {
        row_ix: usize,
        from: From,
        start: usize,
    },
    LogStep {
        row_ix: usize,
        from: From,
        start: usize,
        step_ix: usize,
        /// Indented under an expanded kind-group.
        indented: bool,
        first_in_rail: bool,
        last_in_rail: bool,
    },
    LogGroup {
        row_ix: usize,
        from: From,
        start: usize,
        group_ix: usize,
        first_in_rail: bool,
        last_in_rail: bool,
    },
    LogFooter {
        row_ix: usize,
        from: From,
        start: usize,
    },
}

impl ViewRow {
    /// The logical [`Row`] index in `TaskView::rows` this list item belongs to.
    pub(in crate::panes::agents_panel) fn chat_row(&self) -> usize {
        match *self {
            Self::Chat(row_ix)
            | Self::LogHeader { row_ix, .. }
            | Self::LogStep { row_ix, .. }
            | Self::LogGroup { row_ix, .. }
            | Self::LogFooter { row_ix, .. } => row_ix,
        }
    }

    /// Continuation rows of an open log sit flush under the row above them so
    /// the left rail border connects seamlessly without the 12px inter-row gap.
    pub(in crate::panes::agents_panel) fn is_log_continuation(&self) -> bool {
        matches!(self, Self::LogStep { .. } | Self::LogGroup { .. } | Self::LogFooter { .. })
    }

    /// The `(from, start)` log key if this row is part of an open expanded log.
    pub(in crate::panes::agents_panel) fn log_key(&self) -> Option<(From, usize)> {
        match *self {
            Self::Chat(_) => None,
            Self::LogHeader { from, start, .. }
            | Self::LogStep { from, start, .. }
            | Self::LogGroup { from, start, .. }
            | Self::LogFooter { from, start, .. } => Some((from, start)),
        }
    }
}

/// A log's computed model, cached on `TaskView` so scrolling never recomputes
/// steps, edit line diffs/hashes, kind groups, or folded file chips.
pub(in crate::panes::agents_panel) struct CachedLog {
    pub range: Range<usize>,
    pub live: bool,
    pub open: bool,
    pub all: bool,
    /// Whether this log is currently filtered to show only failed steps.
    pub failed_only: bool,
    /// Number of failed steps (`End::Failed(_)`) in [`Self::steps`].
    pub failed_count: usize,
    pub stopped: bool,
    pub run_stopped: bool,
    pub waiting: bool,
    /// Whether this log was the last work of its turn when cached.
    pub last_of_turn: bool,
    /// Whether any step in this log was [`End::Running`] when cached.
    pub has_running: bool,
    /// Marked dirty by a session event (item/guard/status/needs-you/flock/flow
    /// update) so the next cache refresh rebuilds it while keeping the old
    /// entry around for per-step remeasure diffing.
    pub dirty: bool,
    pub steps: Vec<Step>,
    pub title: String,
    pub rest: String,
    /// Each kind's line, folded (a long log not showing every step).
    pub groups: Option<Vec<(SharedString, Vec<usize>, GroupLine)>>,
    pub chips: Vec<Chip>,
}

impl CachedLog {
    /// Whether this log is a single finished thought: opening its header
    /// ("› Thought 4s") shows the thoughts box directly without a redundant
    /// second "Thought" dropdown row underneath.
    pub(in crate::panes::agents_panel) fn is_single_thought(&self) -> bool {
        self.steps.len() == 1 && self.steps[0].kind == thought::ID && self.steps[0].end != End::Running
    }

    /// Whether rows in this log reserve a chevron column: always true when
    /// grouped, failed-filtered, or when any step can open, so clicking a step
    /// never shifts rows horizontally.
    pub(in crate::panes::agents_panel) fn has_chevrons(&self) -> bool {
        self.groups.is_some() || self.failed_only || self.steps.iter().any(|step| step.opens)
    }
}

/// Expand one [`CachedLog`] at logical row `row_ix` into the virtualized
/// [`ViewRow`]s fed to `TaskView`'s `ListState`.
pub(in crate::panes::agents_panel) fn expand_log_rows(
    row_ix: usize,
    from: From,
    start: usize,
    log: &CachedLog,
    open_groups: &HashSet<(From, usize, SharedString)>,
    out: &mut Vec<ViewRow>,
) {
    if !log.open {
        out.push(ViewRow::Chat(row_ix));
        return;
    }
    out.push(ViewRow::LogHeader { row_ix, from, start });
    let rail_start = out.len();
    if log.failed_only {
        for (step_ix, step) in log.steps.iter().enumerate() {
            if matches!(step.end, End::Failed(_)) {
                out.push(ViewRow::LogStep { row_ix, from, start, step_ix, indented: false, first_in_rail: false, last_in_rail: false });
            }
        }
    } else {
        match &log.groups {
            Some(groups) => {
                for (group_ix, (group_key, members, _)) in groups.iter().enumerate() {
                    if let [only] = members.as_slice() {
                        out.push(ViewRow::LogStep {
                            row_ix,
                            from,
                            start,
                            step_ix: *only,
                            indented: false,
                            first_in_rail: false,
                            last_in_rail: false,
                        });
                        continue;
                    }
                    let open_group = open_groups.contains(&(from, start, group_key.clone()));
                    out.push(ViewRow::LogGroup { row_ix, from, start, group_ix, first_in_rail: false, last_in_rail: false });
                    if open_group {
                        for &step_ix in members {
                            out.push(ViewRow::LogStep {
                                row_ix,
                                from,
                                start,
                                step_ix,
                                indented: true,
                                first_in_rail: false,
                                last_in_rail: false,
                            });
                        }
                    }
                }
                // What runs now shows on its own, after the kinds.
                for (step_ix, step) in log.steps.iter().enumerate() {
                    if step.end == End::Running {
                        out.push(ViewRow::LogStep {
                            row_ix,
                            from,
                            start,
                            step_ix,
                            indented: false,
                            first_in_rail: false,
                            last_in_rail: false,
                        });
                    }
                }
            }
            None => {
                for step_ix in 0..log.steps.len() {
                    out.push(ViewRow::LogStep { row_ix, from, start, step_ix, indented: false, first_in_rail: false, last_in_rail: false });
                }
            }
        }
    }
    let rail_end = out.len();
    if rail_end > rail_start {
        match &mut out[rail_start] {
            ViewRow::LogStep { first_in_rail, .. } | ViewRow::LogGroup { first_in_rail, .. } => *first_in_rail = true,
            _ => {}
        }
        match &mut out[rail_end - 1] {
            ViewRow::LogStep { last_in_rail, .. } | ViewRow::LogGroup { last_in_rail, .. } => *last_in_rail = true,
            _ => {}
        }
    }
    if log.live || log.steps.len() >= LONG || log.stopped || log.failed_only || (log.failed_count > 0 && log.steps.len() > log.failed_count)
    {
        out.push(ViewRow::LogFooter { row_ix, from, start });
    }
}

/// The header's title and rest for the log over item `range` of `session`:
/// [`paused_header`] or [`header`], and before the first step what it waits
/// for ([`waiting_for_reply`]; a compaction has its own banner).
fn head_text(
    session: &AgentSession,
    steps: &[Step],
    range: Range<usize>,
    live: bool,
    open: bool,
    paused: bool,
    took: Duration,
) -> (String, String) {
    let items = session.items();
    if paused {
        return paused_header(steps, items, open, took);
    }
    let (title, rest) = header(steps, items, live, open, took);
    let waiting = (live && session.compacting().is_none())
        .then(|| waiting_for_reply(steps, items.get(range).unwrap_or_default(), session.usage().context_tokens))
        .flatten();
    (title, waiting.unwrap_or(rest))
}

impl TaskView {
    /// When the log at `from` is paused by the user (#349): its clock stops at
    /// the pause and the lead's log shows Resume.
    fn log_paused_since(&self, from: From, live: bool, cx: &App) -> Option<SystemTime> {
        live.then(|| {
            let agent = match from {
                From::Shown => self.agent.as_deref().map(str::to_string),
                From::Agent(ix) => self.session.read(cx).subagents().get(ix).map(|agent| agent.name.clone()),
            };
            let since = crate::tasks::paused(&self.session, cx).since;
            since.filter(|_| crate::tasks::held(&self.session, agent.as_deref().unwrap_or_default(), cx))
        })
        .flatten()
    }

    /// Build the cached model for one [`Row::Log`].
    pub(in crate::panes::agents_panel) fn build_cached_log(
        &self,
        from: From,
        range: Range<usize>,
        live: bool,
        cx: &App,
    ) -> Option<CachedLog> {
        let source = self.source(from, cx)?;
        let key = (from, range.start);
        let toggled = self.logs_toggled.get(&key).copied();
        let all = self.all_steps.contains(&key);
        let wants_failed_only = self.failed_only.contains(&key);
        let paused_since = self.log_paused_since(from, live, cx);
        let session = source.read(cx);
        let items = session.items();
        let waiting_ids: Vec<ItemId> = session.approvals().filter_map(|approval| approval.tool.clone()).collect();
        let ended = |id: &ItemId| session.thought_end(id);
        let began = |id: &ItemId| session.ran_from(id);
        let facts = Facts {
            items,
            times: session.times(),
            working: live || turn_runs(session),
            waiting: &waiting_ids,
            ended: &ended,
            began: &began,
        };
        let mut steps = guard::with_guards(steps(range.clone(), &facts), items, session.guards());
        agents::name_agents(&mut steps, self.session.read(cx).subagents());
        // A log waiting on you, or one you stopped, stays open on where
        // it is; so does the last one of a run you stopped, whatever
        // its own calls say (the lead stopped waiting on its agents).
        let waiting = steps.iter().any(super::waits_on_you);
        let is_last_of_turn = last_of_turn(items, range.end);
        let run_stopped =
            !live && !waiting && from == From::Shown && self.agent.is_none() && crate::tasks::was_stopped(session) && is_last_of_turn;
        let stopped = run_stopped || (!live && !waiting && super::turn_stopped(&steps, items));
        let has_running = steps.iter().any(|step| step.end == End::Running);
        let failed_count = steps.iter().filter(|step| matches!(step.end, End::Failed(_))).count();
        let open = toggled.unwrap_or(live || stopped || waiting);
        let failed_only = open && wants_failed_only && failed_count > 0;
        let turn_end = range.end.checked_sub(1).and_then(|last| items.get(last)).and_then(|item| session.turn_end(item.id()));
        let took = span_until(items, session.times(), range.clone(), live, paused_since.unwrap_or_else(SystemTime::now), turn_end);
        let (title, rest) = head_text(session, &steps, range.clone(), live, open, paused_since.is_some(), took);
        let folded = (open && steps.len() >= LONG && !all && !failed_only).then(|| {
            groups(&steps, items)
                .into_iter()
                .map(|group| {
                    let line = group_line(&group, &steps, items);
                    (group.key, group.steps, line)
                })
                .collect()
        });
        let chips = if open || live {
            Vec::new()
        } else {
            // Each file once, from before the log to after it; the
            // task's own changes as you left them (an undone line).
            let mut files = crate::changes::edits::turn_changes(items, range.clone(), &[], session.cwd());
            if from == From::Shown
                && self.agent.is_none()
                && let Some(set) = crate::changes::sessions::existing(&self.session, cx)
            {
                set.read(cx).recount(&mut files, range.clone(), cx);
            }
            chips(files.into_iter().map(|file| (file.path, (file.added, file.removed))).collect(), &steps, items, session.guards())
        };
        Some(CachedLog {
            range,
            live,
            open,
            all,
            failed_only,
            failed_count,
            stopped,
            run_stopped,
            waiting,
            last_of_turn: is_last_of_turn,
            has_running,
            dirty: false,
            steps,
            title,
            rest,
            groups: folded,
            chips,
        })
    }

    /// Ensure the cached model for `(from, range, live)` exists (rebuilding
    /// only if absent or out of sync).
    fn ensure_cached_log(&mut self, from: From, range: Range<usize>, live: bool, cx: &App) -> bool {
        let key = (from, range.start);
        let all = self.all_steps.contains(&key);
        let wants_failed_only = self.failed_only.contains(&key);
        let toggled = self.logs_toggled.get(&key).copied();
        let needs_build = match self.log_cache.get(&key) {
            None => true,
            Some(cached) => {
                let want_open = toggled.unwrap_or(cached.open);
                cached.dirty
                    || cached.range != range
                    || cached.live != live
                    || cached.all != all
                    || cached.failed_only != (want_open && wants_failed_only && cached.failed_count > 0)
                    || toggled.is_some_and(|want| want != cached.open)
            }
        };
        if needs_build {
            if let Some(model) = self.build_cached_log(from, range, live, cx) {
                self.log_cache.insert(key, model);
                true
            } else {
                self.log_cache.remove(&key);
                false
            }
        } else {
            true
        }
    }

    /// Recompute the header's title and rest for a live log without rebuilding
    /// its steps (so 1s clock ticks and pause/resume stay O(steps) cheap and
    /// never re-hash edit diffs).
    fn live_log_header_text(&self, from: From, cached: &CachedLog, paused_since: Option<SystemTime>, cx: &App) -> (String, String) {
        if !cached.live {
            return (cached.title.clone(), cached.rest.clone());
        }
        let Some(source) = self.source(from, cx) else {
            return (cached.title.clone(), cached.rest.clone());
        };
        let session = source.read(cx);
        let items = session.items();
        let turn_end = cached.range.end.checked_sub(1).and_then(|last| items.get(last)).and_then(|item| session.turn_end(item.id()));
        let took =
            span_until(items, session.times(), cached.range.clone(), cached.live, paused_since.unwrap_or_else(SystemTime::now), turn_end);
        head_text(session, &cached.steps, cached.range.clone(), cached.live, cached.open, paused_since.is_some(), took)
    }

    /// Build the clickable header line shared by folded and open work logs.
    fn log_head_element(
        &self,
        from: From,
        start: usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Option<(Stateful<Div>, Option<SystemTime>)> {
        let cached = self.log_cache.get(&(from, start))?;
        let paused_since = self.log_paused_since(from, cached.live, cx);
        if cached.live && paused_since.is_none() {
            self.redraw_in(Duration::from_secs(1), cx);
        }
        let (title, rest) = self.live_log_header_text(from, cached, paused_since, cx);
        let role = match from {
            From::Agent(agent) => self.session.read(cx).subagents().get(agent).map(crate::tasks::agent_role),
            From::Shown => None,
        };
        let open = cached.open;
        let live = cached.live;
        let waiting = cached.waiting;
        let failed_count = cached.failed_count;
        let failed_only = cached.failed_only;
        let default_open = live || cached.stopped || waiting;
        let label = format!("{title}{rest}");
        let hover = t.surface_hover;
        let key = (from, start);
        let log_chev_id = SharedString::from(format!("chat-log-chev-{}-{start}", super::from_id(from)));
        let failed_pill = (failed_count > 0).then(|| {
            let text = if failed_only { format!("{failed_count} failed \u{00d7}") } else { format!("{failed_count} failed") };
            let aria = if failed_only {
                format!("Clear failure filter ({failed_count} failed)")
            } else {
                format!("Show only {failed_count} failed")
            };
            let bg = if failed_only { t.red } else { with_alpha(t.red, 0x29) };
            let hover_bg = if failed_only { t.red.opacity(0.88) } else { with_alpha(t.red, 0x3d) };
            let fg = if failed_only { t.on_danger } else { t.red };
            div()
                .id(SharedString::from(format!("chat-log-failed-{}-{start}", super::from_id(from))))
                .control(accesskit::Role::Button, aria, t)
                .flex_none()
                .px(px(6.))
                .py(px(1.))
                .rounded(px(8.))
                .bg(bg)
                .cursor_pointer()
                .hover(move |this| this.bg(hover_bg))
                .text_size(px(10.5))
                .line_height(px(13.))
                .font_weight(if failed_only { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(fg)
                .whitespace_nowrap()
                .child(SharedString::from(text))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_failed_only(key, cx);
                }))
        });
        let head = h_flex()
            .id(SharedString::from(format!("chat-log-{}-{start}", super::from_id(from))))
            .control(accesskit::Role::Button, label, t)
            .aria_expanded(open)
            .w_full()
            .gap(px(6.))
            .h(px(if open { 24. } else { 15. }))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(div().flex_none().w(px(14.)).flex().justify_center().child(crate::motion::chevron(log_chev_id, open, 12., t.text_muted)))
            .children(role.map(|role| role_icon(role, 13., t)))
            .when(live && !waiting && paused_since.is_none(), |this| this.child(crate::kit::spinner(13., t.blue)))
            .when(paused_since.is_some() && !waiting, |this| this.child(Icon::new(IconName::Pause).size(px(13.)).text_color(t.text_muted)))
            .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(SharedString::from(title)))
            .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(rest)))
            .children(failed_pill)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_log(key, default_open, cx)));
        Some((head, paused_since))
    }

    /// Folded (or empty-lead) [`Row::Log`]: header, optional chips, optional
    /// stop/paused card.
    pub(in crate::panes::agents_panel) fn render_log(
        &mut self,
        from: From,
        range: Range<usize>,
        live: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.ensure_cached_log(from, range.clone(), live, cx) {
            return div().into_any_element();
        }
        let key = (from, range.start);
        let (stopped, run_stopped) = match self.log_cache.get(&key) {
            Some(cached) => (cached.stopped, cached.run_stopped),
            None => return div().into_any_element(),
        };
        let Some((head, paused_since)) = self.log_head_element(from, range.start, t, cx) else {
            return div().into_any_element();
        };
        let stop_card = if stopped { self.stopped_card(from, range.clone(), run_stopped, t, cx) } else { None };
        let stop_card = stop_card.or_else(|| self.paused_card(from, paused_since.is_some(), t, cx));
        let mut log = v_flex().w_full().child(head);
        if let Some(cached) = self.log_cache.get(&key)
            && !cached.chips.is_empty()
        {
            let chips_id = SharedString::from(format!("chat-log-chips-{}-{}", super::from_id(from), range.start));
            log = log.gap(px(4.)).child(crate::motion::enter_fade(chips_id, self.render_chips(key, &cached.chips, t, cx), cx));
        }
        log.children(stop_card.map(|card| div().w_full().pt(px(8.)).child(card))).into_any_element()
    }

    /// Header row of an open virtualized work log ([`ViewRow::LogHeader`]).
    pub(in crate::panes::agents_panel) fn render_log_header(
        &self,
        from: From,
        start: usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((head, _)) = self.log_head_element(from, start, t, cx) else {
            return div().into_any_element();
        };
        let key = (from, start);
        let filter_banner = self.log_cache.get(&key).filter(|cached| cached.open && cached.failed_only).map(|cached| {
            let label = format!("Showing only failed steps ({} of {})", cached.failed_count, cached.steps.len());
            h_flex()
                .w_full()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(with_alpha(t.red, 0x12))
                .border_1()
                .border_color(with_alpha(t.red, 0x24))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.error_text)
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("chat-log-failed-clear-{}-{start}", super::from_id(from))))
                        .control(accesskit::Role::Button, "Show all steps", t)
                        .flex_none()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child("Show all")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_all_steps(key, cx))),
                )
        });
        match filter_banner {
            Some(banner) => v_flex().w_full().gap(px(4.)).pb(px(4.)).child(head).child(banner).into_any_element(),
            None => head.into_any_element(),
        }
    }

    /// One step row inside an open virtualized work log ([`ViewRow::LogStep`]).
    #[allow(clippy::too_many_arguments)] // Renders one virtualized rail step with its position flags and GPUI context.
    pub(in crate::panes::agents_panel) fn render_log_step_row(
        &mut self,
        from: From,
        start: usize,
        step_ix: usize,
        indented: bool,
        first_in_rail: bool,
        last_in_rail: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((live, chevrons, single_thought, mut step)) = self.log_cache.get(&(from, start)).and_then(|cached| {
            let step = cached.steps.get(step_ix)?.clone();
            Some((cached.live, cached.has_chevrons(), cached.is_single_thought() && !indented, step))
        }) else {
            return div().into_any_element();
        };
        if live && self.log_paused_since(from, live, cx).is_none() {
            self.redraw_in(Duration::from_secs(1), cx);
        }
        let open = single_thought || self.step_is_open(from, &step);
        let body_item = (open || step.shows_body)
            .then(|| self.source(from, cx).and_then(|source| source.read(cx).items().get(step.item).cloned()))
            .flatten();
        if let Some(Item::Thinking { text, .. }) = &body_item
            && step.end != End::Running
        {
            self.ensure_thought_text(from, step.item, text, cx);
        }
        if single_thought && let Some(Item::Thinking { id, text }) = &body_item {
            let at = At { from, item: step.item };
            let body = Body { at, indent: 0., view: self, t };
            let state = self.thought_texts.get(&(from, step.item)).map(|(_, state)| state);
            let inner = div().w_full().py(px(4.)).child(thought::body(id, text, &step, &body, state, cx)).into_any_element();
            return rail_wrap(inner, false, first_in_rail, last_in_rail, t);
        }
        // Refresh elapsed time for a currently running timed step without
        // recomputing the rest of the log.
        if step.end == End::Running
            && kind(step.kind).timed()
            && let Some(source) = self.source(from, cx)
        {
            let session = source.read(cx);
            if let Some(Item::Tool(call)) = session.items().get(step.item) {
                step.time = session
                    .ran_from(&call.id)
                    .or_else(|| session.times().get(step.item).copied())
                    .and_then(|started| SystemTime::now().duration_since(started).ok());
            }
        }
        let inner = self.render_log_step(&step, from, chevrons, body_item.as_ref(), t, cx);
        rail_wrap(inner, indented, first_in_rail, last_in_rail, t)
    }

    /// One folded kind-group row inside an open virtualized work log
    /// ([`ViewRow::LogGroup`]).
    #[allow(clippy::too_many_arguments)] // Renders one virtualized rail group with its position flags and GPUI context.
    pub(in crate::panes::agents_panel) fn render_log_group_row(
        &self,
        from: From,
        start: usize,
        group_ix: usize,
        first_in_rail: bool,
        last_in_rail: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(cached) = self.log_cache.get(&(from, start)) else {
            return div().into_any_element();
        };
        let Some((group_key, _, line)) = cached.groups.as_ref().and_then(|groups| groups.get(group_ix)) else {
            return div().into_any_element();
        };
        let key = (from, start);
        let open_group = self.open_groups.contains(&(from, start, group_key.clone()));
        let inner = self.render_group(key, group_key.clone(), line, open_group, t, cx);
        rail_wrap(inner, false, first_in_rail, last_in_rail, t)
    }

    /// Footer row of an open virtualized work log ([`ViewRow::LogFooter`]):
    /// live `after_log`, "Show all N steps" / "Show by kind", and stop/paused
    /// card.
    pub(in crate::panes::agents_panel) fn render_log_footer(
        &mut self,
        from: From,
        start: usize,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (from, start);
        let Some((range, live, stopped, run_stopped, step_count, all, failed_count, failed_only)) =
            self.log_cache.get(&key).map(|cached| {
                (
                    cached.range.clone(),
                    cached.live,
                    cached.stopped,
                    cached.run_stopped,
                    cached.steps.len(),
                    cached.all,
                    cached.failed_count,
                    cached.failed_only,
                )
            })
        else {
            return div().into_any_element();
        };
        let paused_since = self.log_paused_since(from, live, cx);
        let stop_card = if stopped { self.stopped_card(from, range.clone(), run_stopped, t, cx) } else { None };
        let stop_card = stop_card.or_else(|| self.paused_card(from, paused_since.is_some(), t, cx));
        let mut footer = v_flex().w_full();
        if live {
            footer = footer.children(self.after_log(from, range, t, cx));
        }
        let show_failed_link = failed_only || (failed_count > 0 && step_count > failed_count);
        if step_count >= LONG || show_failed_link {
            let mut links = h_flex().w_full().pt(px(8.)).pl(px(21.)).gap(px(7.));
            let mut has_link = false;
            let sep = |t: &Tokens| div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child("\u{00b7}");
            if failed_only {
                let all_label = format!("Show all {step_count} steps");
                links = links.child(
                    div()
                        .id(SharedString::from(format!("chat-log-all-{}-{start}", super::from_id(from))))
                        .control(accesskit::Role::Button, all_label.clone(), t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child(SharedString::from(all_label))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_all_steps(key, cx))),
                );
                has_link = true;
                if step_count >= LONG {
                    links = links.child(sep(t)).child(
                        div()
                            .id(SharedString::from(format!("chat-log-by-kind-{}-{start}", super::from_id(from))))
                            .control(accesskit::Role::Button, "Show by kind", t)
                            .text_size(px(11.5))
                            .text_color(t.blue)
                            .cursor_pointer()
                            .hover(|this| this.underline())
                            .child("Show by kind")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.show_by_kind(key, cx))),
                    );
                }
            } else if step_count >= LONG {
                let label = if all { "Show by kind".to_string() } else { format!("Show all {step_count} steps") };
                links = links.child(
                    div()
                        .id(SharedString::from(format!("chat-log-all-{}-{start}", super::from_id(from))))
                        .control(accesskit::Role::Button, label.clone(), t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child(SharedString::from(label))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_all(key, cx))),
                );
                has_link = true;
            }
            if show_failed_link {
                if has_link {
                    links = links.child(sep(t));
                }
                let failed_label = if failed_only { format!("{failed_count} failed") } else { format!("Show {failed_count} failed") };
                links = links.child(
                    div()
                        .id(SharedString::from(format!("chat-log-footer-failed-{}-{start}", super::from_id(from))))
                        .control(accesskit::Role::Button, failed_label.clone(), t)
                        .text_size(px(11.5))
                        .font_weight(if failed_only { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .text_color(t.red)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child(SharedString::from(failed_label))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_failed_only(key, cx))),
                );
            }
            footer = footer.child(links);
        }
        footer.children(stop_card.map(|card| div().w_full().pt(px(8.)).child(card))).into_any_element()
    }

    /// Whether `step` is currently expanded in `from`'s transcript.
    fn step_is_open(&self, from: From, step: &Step) -> bool {
        if !step.opens {
            return false;
        }
        match &step.guard_id {
            Some(guard_id) => self.open_guards.contains(&(from, guard_id.clone())),
            None => self.open_steps.contains(&(from, step.item)),
        }
    }

    /// One step: its line and, opened (or always, for some), its body.
    fn render_log_step(
        &self,
        step: &Step,
        from: From,
        chevrons: bool,
        body_item: Option<&Item>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let at = At { from, item: step.item };
        let open = self.step_is_open(from, step);
        let (chev_id, step_id, body_id) = match &step.guard_id {
            Some(guard_id) => {
                let prefix = super::from_id(from);
                (
                    SharedString::from(format!("chat-guard-chev-{prefix}-{guard_id}")),
                    SharedString::from(format!("chat-guard-step-{prefix}-{guard_id}")),
                    SharedString::from(format!("chat-guard-body-{prefix}-{guard_id}")),
                )
            }
            None => (at.id("chev"), at.id("step"), at.id("body")),
        };
        let chevron = (chevrons && step.opens).then(|| crate::motion::chevron(chev_id, open, 12., t.text_faint));
        let object = if open { step.opened.as_ref().unwrap_or(&step.object) } else { &step.object };
        let line = step_line(step, object, chevrons, chevron, Some(at), t, cx);
        let line = if step.opens {
            let hover = t.surface_hover;
            let item = step.item;
            let guard_id = step.guard_id.clone();
            line.id(step_id)
                .control(accesskit::Role::Button, step_label(step), t)
                .aria_expanded(open)
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| match &guard_id {
                    Some(guard_id) => this.toggle_guard_step(from, guard_id.clone(), cx),
                    None => this.toggle_step(from, item, cx),
                }))
                .into_any_element()
        } else {
            line.into_any_element()
        };
        let indent = (if chevrons { 21. } else { 0. }) + icon_size(step.icon) + 9.;
        let body = body_item.filter(|_| open || step.shows_body).and_then(|item| {
            let body = Body { at, indent, view: self, t };
            let inner = match item {
                Item::Thinking { id, text } => {
                    let state = self.thought_texts.get(&(from, step.item)).map(|(_, state)| state);
                    Some(thought::body(id, text, step, &body, state, cx))
                }
                Item::Tool(call) => kind(step.kind)
                    .body(call, step, &body, cx)
                    .or_else(|| matches!(step.end, End::Failed(_)).then(|| render_failed_body(call, &body, cx)).flatten()),
                _ => None,
            }?;
            Some(if open { crate::motion::pop_in(body_id, inner, -3., cx) } else { inner })
        });
        v_flex().w_full().gap(px(5.)).py(px(4.)).child(line).children(body).into_any_element()
    }

    /// A kind's line in a long log: "› Read  12 files  3.1s".
    fn render_group(
        &self,
        key: (From, usize),
        group: SharedString,
        line: &GroupLine,
        open: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = Step {
            item: key.1,
            kind: "",
            icon: line.icon,
            verb: line.verb.clone(),
            object: line.object.clone(),
            detail: None,
            range: None,
            counts: line.counts,
            badge: None,
            end: line.end.clone(),
            opens: true,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        };
        let hover = t.surface_hover;
        let id = SharedString::from(format!("chat-group-{}-{}-{group}", super::from_id(key.0), key.1));
        let chev_id = SharedString::from(format!("chat-group-chev-{}-{}-{group}", super::from_id(key.0), key.1));
        let toggled = (key.0, key.1, group);
        let row = step_line(&step, &step.object, true, Some(crate::motion::chevron(chev_id, open, 12., t.text_faint)), None, t, cx)
            .id(id)
            .control(accesskit::Role::Button, step_label(&step), t)
            .aria_expanded(open)
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_group(toggled.clone(), cx)));
        div().w_full().py(px(4.)).child(row).into_any_element()
    }

    /// The chips under a folded log: "gutter.rs +4 −1  cargo check passed",
    /// and under them each guard's pause with how it was answered.
    fn render_chips(&self, key: (From, usize), chips: &[Chip], t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let mut row = h_flex().w_full().pl(px(21.)).gap(px(7.)).overflow_hidden();
        let mut row_used = false;
        let mut pauses: Vec<AnyElement> = Vec::new();
        for (ix, chip) in chips.iter().enumerate() {
            row_used |= !matches!(chip, Chip::Pause(..));
            match chip {
                Chip::File(path, counts, range) => {
                    let id = SharedString::from(format!("chat-log-chip-{}-{}-{ix}", super::from_id(key.0), key.1));
                    row = row.child(file_chip_link(id, key.0, path, *range, t, cx));
                    if let Some(counts) = counts {
                        row = row.children(counts_view(*counts, t));
                    }
                }
                Chip::Command(command, badge, end) => {
                    row = row
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_secondary)
                                .child(command.clone()),
                        )
                        .children(badge.as_ref().map(|badge| badge_view(badge, t)))
                        .children(end_view(end, t).filter(|_| !matches!(end, End::Took(_))));
                }
                Chip::Pause(name, badge) => pauses.push(
                    h_flex()
                        .w_full()
                        .pl(px(21.))
                        .gap(px(7.))
                        .overflow_hidden()
                        .child(
                            Icon::new(IconName::ShieldQuestionMark)
                                .size(px(icon_size(IconName::ShieldQuestionMark)))
                                .text_color(t.text_muted),
                        )
                        .child(div().flex_none().text_size(px(11.5)).text_color(t.text_secondary).child(name.clone()))
                        .child(badge_view(badge, t))
                        .into_any_element(),
                ),
            }
        }
        v_flex().w_full().gap(px(4.)).when(row_used, |this| this.child(row)).children(pauses).into_any_element()
    }

    pub(in crate::panes::agents_panel) fn toggle_log(&mut self, key: (From, usize), live: bool, cx: &mut Context<Self>) {
        let open = self.logs_toggled.get(&key).copied().unwrap_or(live);
        self.logs_toggled.insert(key, !open);
        if open {
            self.failed_only.remove(&key);
        }
        self.refresh_log_entry(key, cx);
        let row_ix = self.rows.iter().position(|row| matches!(row, Row::Log { from, range, .. } if (*from, range.start) == key));
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key) || row_ix == Some(vr.chat_row()));
        cx.notify();
    }

    /// Ensure the cached Markdown [`TextViewState`] for opened thought
    /// `(from, item)` exists and matches its current inline preview.
    fn ensure_thought_text(&mut self, from: From, item: usize, text: &str, cx: &mut Context<Self>) {
        let preview = thought::inline_preview(text).text;
        if let Some((cached, state)) = self.thought_texts.get_mut(&(from, item)) {
            if cached.as_str() != preview.as_str() {
                let display = thought::markdown_for_display(&preview);
                state.update(cx, |state, cx| state.set_text(&display, cx));
                *cached = preview;
            }
            return;
        }
        let state = thought::text_state(&preview, cx);
        self.thought_texts.insert((from, item), (preview, state));
    }

    /// Open step `item` of `from`'s transcript, or fold it.
    pub(in crate::panes::agents_panel) fn toggle_step(&mut self, from: From, item: usize, cx: &mut Context<Self>) {
        if !self.open_steps.remove(&(from, item)) {
            self.open_steps.insert((from, item));
            // An opened thought's text is selectable.
            let text = self.source(from, cx).and_then(|source| match source.read(cx).items().get(item) {
                Some(Item::Thinking { text, .. }) => Some(text.clone()),
                _ => None,
            });
            if let Some(text) = text {
                self.ensure_thought_text(from, item, &text, cx);
            }
        }
        self.remeasure_step(from, item);
        cx.notify();
    }

    /// Open guard step `guard_id` of `from`'s transcript, or fold it.
    pub(in crate::panes::agents_panel) fn toggle_guard_step(&mut self, from: From, guard_id: Arc<str>, cx: &mut Context<Self>) {
        if !self.open_guards.remove(&(from, guard_id.clone())) {
            self.open_guards.insert((from, guard_id.clone()));
        }
        self.remeasure_guard_step(from, &guard_id);
        cx.notify();
    }

    fn toggle_group(&mut self, key: (From, usize, SharedString), cx: &mut Context<Self>) {
        if !self.open_groups.remove(&key) {
            self.open_groups.insert(key);
        }
        self.sync_view_rows();
        cx.notify();
    }

    fn toggle_all(&mut self, key: (From, usize), cx: &mut Context<Self>) {
        self.failed_only.remove(&key);
        if !self.all_steps.remove(&key) {
            self.all_steps.insert(key);
        }
        self.refresh_log_entry(key, cx);
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key));
        cx.notify();
    }

    /// Filter work log `key` to only its failed steps (opening the log and
    /// auto-expanding each openable failed step), or clear the filter.
    fn toggle_failed_only(&mut self, key: (From, usize), cx: &mut Context<Self>) {
        let enabling = !self.failed_only.remove(&key);
        if enabling {
            self.failed_only.insert(key);
            self.logs_toggled.insert(key, true);
        }
        self.refresh_log_entry(key, cx);
        if enabling && let Some(cached) = self.log_cache.get(&key) {
            for step in &cached.steps {
                if matches!(step.end, End::Failed(_)) && step.opens {
                    self.open_steps.insert((key.0, step.item));
                }
            }
        }
        let row_ix = self.rows.iter().position(|row| matches!(row, Row::Log { from, range, .. } if (*from, range.start) == key));
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key) || row_ix == Some(vr.chat_row()));
        cx.notify();
    }

    /// Clear the failure filter and show every step of log `key`.
    fn show_all_steps(&mut self, key: (From, usize), cx: &mut Context<Self>) {
        self.failed_only.remove(&key);
        if self.log_cache.get(&key).is_some_and(|cached| cached.steps.len() >= LONG) {
            self.all_steps.insert(key);
        }
        self.refresh_log_entry(key, cx);
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key));
        cx.notify();
    }

    /// Clear the failure filter and fold long log `key` back by kind.
    fn show_by_kind(&mut self, key: (From, usize), cx: &mut Context<Self>) {
        self.failed_only.remove(&key);
        self.all_steps.remove(&key);
        self.refresh_log_entry(key, cx);
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key));
        cx.notify();
    }

    /// Recompute the single cached log entry `key` after its toggle state
    /// (`logs_toggled`, `all_steps`, or `failed_only`) changed.
    fn refresh_log_entry(&mut self, key: (From, usize), cx: &App) {
        let found = self.rows.iter().find_map(|row| match row {
            Row::Log { from, range, live } if (*from, range.start) == key => Some((range.clone(), *live)),
            _ => None,
        });
        if let Some((range, live)) = found {
            if let Some(model) = self.build_cached_log(key.0, range, live, cx) {
                self.log_cache.insert(key, model);
            } else {
                self.log_cache.remove(&key);
            }
        }
    }

    /// Step `item` of `from`'s transcript opened or folded: remeasure just its
    /// virtualized list row (chevron column width stays fixed across toggles).
    fn remeasure_step(&mut self, from: From, item: usize) {
        let log_key = self.rows.iter().find_map(|row| match row {
            Row::Log { from: at, range, .. } if *at == from && (range.contains(&item) || range.start == item) => Some((*at, range.start)),
            _ => None,
        });
        let Some(log_key) = log_key else { return };
        if let Some(step_ix) = self
            .log_cache
            .get(&log_key)
            .and_then(|cached| cached.steps.iter().position(|step| step.item == item && step.guard_id.is_none()))
            && let Some(list_ix) = self.view_rows.iter().position(|row| {
                matches!(row, ViewRow::LogStep { from: at, start, step_ix: at_step, .. } if (*at, *start) == log_key && *at_step == step_ix)
            })
        {
            self.list.remeasure_items(list_ix..list_ix + 1);
        }
    }

    /// Guard step `guard_id` of `from`'s transcript opened or folded: remeasure
    /// just its virtualized list row.
    fn remeasure_guard_step(&mut self, from: From, guard_id: &str) {
        let found = self.log_cache.iter().find_map(|(&log_key, cached)| {
            if log_key.0 != from {
                return None;
            }
            let step_ix = cached.steps.iter().position(|step| step.guard_id.as_deref() == Some(guard_id))?;
            Some((log_key, step_ix))
        });
        if let Some((log_key, step_ix)) = found
            && let Some(list_ix) = self.view_rows.iter().position(|row| {
                matches!(row, ViewRow::LogStep { from: at, start, step_ix: at_step, .. } if (*at, *start) == log_key && *at_step == step_ix)
            })
        {
            self.list.remeasure_items(list_ix..list_ix + 1);
        }
    }

    /// Open `path` at 1-based `line` (0: where it was), resolving relative paths
    /// against the shown session's working directory.
    pub(in crate::panes::agents_panel) fn open_file_at(&self, path: PathBuf, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_from(From::Shown, path, line, window, cx);
    }

    /// Open `path` from `from`'s transcript at 1-based `line` (0: where it was),
    /// resolving relative paths against that transcript's working directory.
    pub(in crate::panes::agents_panel) fn open_file_from(
        &self,
        from: From,
        path: PathBuf,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .source(from, cx)
            .map(|source| source.read(cx).cwd().to_path_buf())
            .unwrap_or_else(|| self.shown().read(cx).cwd().to_path_buf());
        open_path_at(path, &cwd, line, window, cx);
    }

    /// Open `path` from `from`'s transcript and highlight 1-based inclusive
    /// `range` when present (else open where the file was).
    pub(in crate::panes::agents_panel) fn open_file_range_from(
        &self,
        from: From,
        path: PathBuf,
        range: Option<(u32, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self
            .source(from, cx)
            .map(|source| source.read(cx).cwd().to_path_buf())
            .unwrap_or_else(|| self.shown().read(cx).cwd().to_path_buf());
        match range {
            Some((start, end)) if start > 0 => open_path_range(path, &cwd, start, end, window, cx),
            _ => open_path_at(path, &cwd, 0, window, cx),
        }
    }

    /// Reveal folder `path` in the Files sidebar, resolving relative paths
    /// against the shown session's working directory.
    pub(in crate::panes::agents_panel) fn reveal_folder(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.shown().read(cx).cwd().to_path_buf();
        let path = resolve_path(path, &cwd);
        let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.pin_files(&path, window, cx);
                })
                .ok();
        });
    }
}

/// Wrap one virtualized rail row with the log's continuous left rail line.
fn rail_wrap(inner: AnyElement, indented: bool, first_in_rail: bool, last_in_rail: bool, t: &Tokens) -> AnyElement {
    div()
        .w_full()
        .pl(px(7.))
        .child(
            v_flex()
                .w_full()
                .border_l_1()
                .border_color(t.border_subtle)
                .when(first_in_rail, |this| this.pt(px(1.)))
                .when(last_in_rail, |this| this.pb(px(1.)))
                .pl(px(if indented { 32. } else { 11. }))
                .child(inner),
        )
        .into_any_element()
}

/// Whether nothing of the work comes after item `end`: no step, no prompt.
/// The log ending there is the turn's last.
pub(in crate::panes::agents_panel) fn last_of_turn(items: &[Item], end: usize) -> bool {
    items.get(end..).unwrap_or_default().iter().all(|item| match item {
        Item::User { .. } => false,
        Item::Tool(call) => !super::is_work(call),
        Item::Thinking { text, .. } => text.trim().is_empty(),
        _ => true,
    })
}

/// The chips of a folded log: the files it `changed` with their lines and
/// its last command; a log that changed nothing and ran nothing, the files
/// it read. After them, each guard's pause and how it was answered.
fn chips(changed: Vec<(PathBuf, (usize, usize))>, steps: &[Step], items: &[Item], firings: &[GuardFiring]) -> Vec<Chip> {
    const FILES: usize = 4;
    let mut chips: Vec<Chip> =
        changed.into_iter().take(FILES).map(|(path, counts)| Chip::File(path, (counts != (0, 0)).then_some(counts), None)).collect();
    if let Some(step) = steps.iter().rev().find(|step| step.kind == console::ID) {
        let command = match &step.object {
            Object::Code(command) => command.clone(),
            _ => items
                .get(step.item)
                .and_then(|item| if let Item::Tool(call) = item { Some(console::command(call).into()) } else { None })
                .unwrap_or_default(),
        };
        chips.push(Chip::Command(command, step.badge.clone(), step.end.clone()));
    }
    if chips.is_empty() {
        let mut read: Vec<(PathBuf, Option<(u32, u32)>)> = Vec::new();
        for (path, lines) in steps
            .iter()
            .filter(|step| step.kind == "read")
            .flat_map(|step| items.get(step.item))
            .filter_map(|item| match item {
                Item::Tool(call) => Some(super::read::lines_read(call)),
                _ => None,
            })
            .flatten()
        {
            let span = lines.as_deref().and_then(super::read::line_span);
            if let Some((_, existing)) = read.iter_mut().find(|(known, _)| *known == path) {
                if existing.is_none() {
                    *existing = span;
                }
            } else {
                read.push((path, span));
            }
        }
        chips = read.into_iter().take(FILES).map(|(path, range)| Chip::File(path, None, range)).collect();
    }
    chips.extend(guard::answered_pauses(steps, items, firings).into_iter().map(|(name, badge)| Chip::Pause(name, badge)));
    chips
}

/// "Read  gutter.rs …" for a screen reader.
fn step_label(step: &Step) -> String {
    let object = match &step.object {
        Object::Nothing => String::new(),
        Object::Files(paths) => paths.iter().map(|path| super::file_name(path)).collect::<Vec<_>>().join(", "),
        Object::Code(text)
        | Object::Note(text)
        | Object::Struck(text)
        | Object::Name(text)
        | Object::Place(text)
        | Object::Agent { name: text, .. } => text.to_string(),
    };
    [step.verb.to_string(), object].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// A step's line: its chevron (a box for one when the log shows them), icon,
/// verb, `object`, detail and counts, its badge and its end.
fn step_line(
    step: &Step,
    object: &Object,
    chevrons: bool,
    chevron: Option<AnyElement>,
    at: Option<At>,
    t: &Tokens,
    cx: &mut Context<TaskView>,
) -> Div {
    let running = step.end == End::Running;
    let detail = detail_view(step, object_ref(object), at, t, cx);
    let object = object_view(step, object, at, t, cx);
    h_flex()
        .w_full()
        .min_h(px(16.))
        .gap(px(7.))
        // Guard rows carry a full outcome pill ("paused · you changed its
        // approach"); wrap before crushing the guard's name down to two letters.
        .when(step.kind == guard::ID, |this| this.flex_wrap().gap_y(px(2.)))
        .when(chevrons, |this| this.child(div().flex_none().w(px(14.)).flex().justify_center().children(chevron)))
        // A guard's shield is yellow while its pause waits for you.
        .child(Icon::new(step.icon).size(px(icon_size(step.icon))).text_color(
            if step.kind == guard::ID && step.badge.as_ref().is_some_and(|badge| badge.tone == Tone::Needs) {
                t.yellow
            } else {
                t.text_muted
            },
        ))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if running { t.text } else { t.text_secondary })
                .child(step.verb.clone()),
        )
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap(px(7.))
                .children(object)
                .children(detail)
                .children(step.counts.map(|counts| counts_view(counts, t)).into_iter().flatten()),
        )
        .children(step.badge.as_ref().map(|badge| badge_view(badge, t)))
        // A running step's time before its spinner, a failed one's after
        // what failed.
        .children(step.time.filter(|_| running).map(|time| time_view(super::clock(time), t)))
        .children(end_view(&step.end, t))
        .children(step.time.filter(|_| !running).map(|time| time_view(format_precise_elapsed(time), t)))
}

/// "12s" beside a step's end.
fn time_view(label: String, t: &Tokens) -> Div {
    div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(SharedString::from(label))
}

/// What a step touched: file chips, a query or command in mono, a note.
fn object_view(step: &Step, object: &Object, at: Option<At>, t: &Tokens, cx: &mut Context<TaskView>) -> Option<AnyElement> {
    Some(match object {
        Object::Nothing => return None,
        Object::Files(paths) => {
            let range = step_file_range(step, paths.len());
            h_flex()
                .flex_none()
                .gap(px(7.))
                .children(paths.iter().enumerate().map(|(ix, path)| match at {
                    Some(at) => file_chip_link(at.id(&format!("step-file-{ix}")), at.from, path, range, t, cx).into_any_element(),
                    None => file_chip(path, SharedString::from(super::file_name(path)), t).into_any_element(),
                }))
                .into_any_element()
        }
        Object::Code(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.text_secondary)
            .child(text.clone())
            .into_any_element(),
        Object::Note(text) => {
            div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(text.clone()).into_any_element()
        }
        Object::Name(text) => div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text).child(text.clone()).into_any_element(),
        Object::Place(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.blue)
            .child(text.clone())
            .into_any_element(),
        Object::Agent { name, role } => h_flex()
            .min_w_0()
            .gap(px(5.))
            .child(match role {
                Some(role) => role_icon(*role, if *role == crate::kit::Role::Worker { 13. } else { 15. }, t),
                None => Icon::new(IconName::Laptop).size(px(15.)).text_color(t.blue),
            })
            .child(div().min_w_0().truncate().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name.clone()))
            .into_any_element(),
        Object::Struck(text) => div()
            .min_w_0()
            .truncate()
            .font_family(t.mono_font.clone())
            .text_size(px(11.5))
            .text_color(t.text_muted)
            .line_through()
            .child(text.clone())
            .into_any_element(),
    })
}

/// A file as a chip: its type's icon and its name.
fn file_chip(path: &std::path::Path, name: SharedString, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .h(px(16.))
        .pl(px(5.))
        .pr(px(7.))
        .rounded(px(5.))
        .bg(t.surface_subtle)
        .child(crate::panes::file_icon(path, t.text_muted, t).size(px(14.)))
        .child(div().text_size(px(11.5)).text_color(t.text).child(name))
}

/// A clickable file chip: opens `path` and highlights 1-based inclusive
/// `range` when given (else where it was), stopping propagation so clicking a
/// chip on an expandable step row opens the file instead of toggling the step.
fn file_chip_link(
    id: SharedString,
    from: From,
    path: &std::path::Path,
    range: Option<(u32, u32)>,
    t: &Tokens,
    cx: &mut Context<TaskView>,
) -> Stateful<Div> {
    let name = SharedString::from(super::file_name(path));
    let hover = t.surface_hover;
    let open = path.to_path_buf();
    let aria = match range {
        Some((start, end)) if end > start => format!("Open {name}, lines {start}–{end}"),
        Some((line, _)) => format!("Open {name}, line {line}"),
        None => format!("Open {name}"),
    };
    file_chip(path, name, t)
        .id(id)
        .control(accesskit::Role::Link, aria, t)
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.open_file_range_from(from, open.clone(), range, window, cx);
        }))
}

/// The single file path an [`Object`] names, when it names exactly one.
fn object_ref(object: &Object) -> Option<&PathBuf> {
    match object {
        Object::Files(paths) if paths.len() == 1 => paths.first(),
        _ => None,
    }
}

/// The step's detail ("lines 38–52"). On a single-file step whose detail names
/// one or more line spans, each span is clickable to open and highlight that
/// section in the editor directly.
fn detail_view(step: &Step, single_file: Option<&PathBuf>, at: Option<At>, t: &Tokens, cx: &mut Context<TaskView>) -> Option<AnyElement> {
    let detail = step.detail.as_ref()?;
    let (Some(path), Some(at)) = (single_file, at) else {
        return Some(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(detail.clone()).into_any_element());
    };
    let spans = super::read::line_spans(detail.as_ref());
    if spans.is_empty() {
        return Some(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(detail.clone()).into_any_element());
    }
    let name = super::file_name(path);
    let hover = t.surface_hover;
    if spans.len() == 1 {
        let span = spans[0];
        let open = path.clone();
        let from = at.from;
        let aria = format!("Open {name}, {}", detail);
        return Some(
            div()
                .id(at.id("step-detail"))
                .control(accesskit::Role::Link, aria, t)
                .flex_none()
                .px(px(4.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(detail.clone())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_file_range_from(from, open.clone(), Some(span), window, cx);
                }))
                .into_any_element(),
        );
    }
    let from = at.from;
    Some(
        h_flex()
            .flex_none()
            .gap(px(4.))
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("lines"))
            .children(spans.into_iter().enumerate().map(|(ix, span)| {
                let open = path.clone();
                let label = super::read::format_span(span);
                let aria = format!("Open {name}, lines {label}");
                div()
                    .id(at.id(&format!("step-detail-{ix}")))
                    .control(accesskit::Role::Link, aria, t)
                    .flex_none()
                    .px(px(4.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(SharedString::from(label))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_file_range_from(from, open.clone(), Some(span), window, cx);
                    }))
            }))
            .into_any_element(),
    )
}

/// Open `path` in the workspace at 1-based `line` (0: where it was),
/// resolving relative paths against `cwd`.
pub(in crate::panes::agents_panel) fn open_path_at(path: PathBuf, cwd: &std::path::Path, line: u32, window: &mut Window, cx: &mut App) {
    let path = resolve_path(path, cwd);
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, 0, window, cx)).ok();
    });
}

/// Open `path` in the workspace, highlight 1-based inclusive
/// `start_line..=end_line` when `start_line > 0`, and frame that section in
/// the editor viewport.
pub(in crate::panes::agents_panel) fn open_path_range(
    path: PathBuf,
    cwd: &std::path::Path,
    start_line: u32,
    end_line: u32,
    window: &mut Window,
    cx: &mut App,
) {
    let path = resolve_path(path, cwd);
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        workspace
            .update(cx, |workspace, cx| {
                if start_line > 0 {
                    workspace.open_file_range(path, start_line, end_line.max(start_line), window, cx);
                } else {
                    workspace.open_file_at(path, 0, 0, window, cx);
                }
            })
            .ok();
    });
}

/// Resolve `path` against `cwd` when it is relative.
pub(in crate::panes::agents_panel) fn resolve_path(path: PathBuf, cwd: &std::path::Path) -> PathBuf {
    if path.is_absolute() || path.as_os_str().is_empty() || cwd.as_os_str().is_empty() { path } else { cwd.join(path) }
}

/// The 1-based inclusive line range clicking a step's inline file chip opens
/// and highlights: `step.range`, else the first span of `step.detail`
/// ("lines 38–52") when the step names a single file.
fn step_file_range(step: &Step, file_count: usize) -> Option<(u32, u32)> {
    if file_count == 1 { step.range.or_else(|| step.detail.as_deref().and_then(super::read::line_span)) } else { None }
}

/// "+4  −1".
fn counts_view((added, removed): (usize, usize), t: &Tokens) -> [Div; 2] {
    [
        div().flex_none().text_size(px(11.5)).text_color(t.green).child(SharedString::from(format!("+{added}"))),
        div().flex_none().text_size(px(11.5)).text_color(t.red).child(SharedString::from(format!("−{removed}"))),
    ]
}

/// A pill ("passed"), or a square tag ("MCP").
fn badge_view(badge: &Badge, t: &Tokens) -> AnyElement {
    if badge.tag {
        return div()
            .flex_none()
            .h(px(13.))
            .px(px(5.))
            .rounded(px(4.))
            .bg(t.surface_subtle)
            .text_size(px(10.5))
            .text_color(t.text_muted)
            .child(badge.label.clone())
            .into_any_element();
    }
    pill(badge.label.clone(), badge.tone, t)
}

/// A rounded pill in `tone`'s colour ("passed", "1 error").
pub(super) fn pill(label: SharedString, tone: Tone, t: &Tokens) -> AnyElement {
    let color = match tone {
        Tone::Good => t.green,
        Tone::Bad => t.red,
        Tone::Needs => t.yellow,
        Tone::Quiet => t.text_muted,
    };
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x29))
        .text_size(px(10.5))
        .line_height(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .whitespace_nowrap()
        .child(label)
        .into_any_element()
}

/// The lines of a failed step's output to show inline, and whether anything
/// was omitted or truncated (which reveals "Show full output →").
fn failure_preview(output: &str) -> (Vec<String>, bool) {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return (Vec::new(), false);
    }
    let mut iter = trimmed.lines();
    let mut cut = false;
    let mut lines = Vec::with_capacity(FAILED_LINES);
    for line in iter.by_ref().take(FAILED_LINES) {
        let line = line.trim_end_matches('\r');
        let mut chars = line.chars();
        let mut shortened: String = chars.by_ref().take(MAX_FAILED_LINE_CHARS).collect();
        if chars.next().is_some() {
            cut = true;
            shortened.push('\u{2026}');
        }
        lines.push(shortened);
    }
    if iter.next().is_some() {
        cut = true;
    }
    (lines, cut)
}

/// Whether `line` reads like a primary error line rather than trailing context.
fn is_error_line(line: &str) -> bool {
    let lower = line.trim_start().to_ascii_lowercase();
    lower.starts_with("error")
        || lower.starts_with("fatal")
        || lower.starts_with("panic")
        || lower.starts_with("failed")
        || lower.starts_with("regex parse error")
        || lower.contains(": error:")
}

/// Tinted error box for any failed step whose kind does not draw a custom
/// failure body: lines of `call.output`, a Copy error button, and "Show full
/// output →" when truncated.
fn render_failed_body(call: &ToolCall, body: &Body, cx: &mut Context<TaskView>) -> Option<AnyElement> {
    let (lines, cut) = failure_preview(&call.output);
    if lines.is_empty() {
        return None;
    }
    let t = body.t;
    let copy_text = call.output.trim().to_string();
    let copy = Btn::new(body.at.id("copy-error"), "Copy error")
        .icon(IconName::Copy)
        .tooltip("Copy the full error output")
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone())));
    let from = body.at.from;
    let item = call.id.clone();
    let full = cut.then(|| {
        super::card::link(body.at.id("full-output"), "Show full output \u{2192}", t)
            .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| view.open_call_output(from, item.clone(), window, cx)))
    });
    let error_box = v_flex()
        .w_full()
        .py(px(6.))
        .px(px(8.))
        .rounded(px(6.))
        .bg(with_alpha(t.red, 0x12))
        .border_1()
        .border_color(with_alpha(t.red, 0x24))
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .line_height(px(16.))
        .children(lines.into_iter().enumerate().map(|(ix, line)| {
            let primary = ix == 0 || is_error_line(&line);
            div()
                .w_full()
                .overflow_hidden()
                .text_color(if primary { t.error_text } else { t.text_secondary })
                .when(ix == 0, |this| this.font_weight(FontWeight::MEDIUM))
                .child(SharedString::from(line))
        }));
    let actions = h_flex().w_full().gap(px(6.)).child(copy).child(div().flex_1()).children(full);
    Some(v_flex().w_full().pl(px(body.indent)).gap(px(5.)).child(error_box).child(actions).into_any_element())
}

/// The right side: one of the six ends.
fn end_view(end: &End, t: &Tokens) -> Option<AnyElement> {
    Some(match end {
        End::Running => div().flex_none().child(crate::kit::spinner(13., t.blue)).into_any_element(),
        End::Took(Some(took)) => {
            div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(format_precise_elapsed(*took)).into_any_element()
        }
        End::Took(None) => return None,
        End::Failed(label) => pill(label.clone().unwrap_or_else(|| "failed".into()), Tone::Bad, t),
        End::NeedsYou => pill("needs you".into(), Tone::Needs, t),
        End::NeverRan => pill("never ran".into(), Tone::Quiet, t),
        End::Stopped => pill("stopped".into(), Tone::Quiet, t),
    })
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        path::{Path, PathBuf},
    };

    use gpui_kit::{SharedString, assets::IconName};

    use super::{CachedLog, End, From, GroupLine, Object, Step, ViewRow, expand_log_rows, resolve_path, step_file_range};

    fn dummy_step(detail: Option<&str>) -> Step {
        Step {
            item: 0,
            kind: "read",
            icon: IconName::FileText,
            verb: "Read".into(),
            object: Object::Files(vec![PathBuf::from("layout.py")]),
            detail: detail.map(|text| text.to_string().into()),
            range: None,
            counts: None,
            badge: None,
            end: End::Took(None),
            opens: true,
            shows_body: false,
            opened: None,
            time: None,
            guard_id: None,
        }
    }

    fn dummy_cached_log(count: usize, open: bool, grouped: bool) -> CachedLog {
        let steps: Vec<Step> = (0..count)
            .map(|ix| {
                let mut step = dummy_step(None);
                step.item = ix;
                step
            })
            .collect();
        let groups = grouped.then(|| {
            vec![
                (
                    SharedString::from("read"),
                    vec![0, 1, 2],
                    GroupLine {
                        icon: IconName::FileText,
                        verb: "Read".into(),
                        object: Object::Note("3 files".into()),
                        counts: None,
                        end: End::Took(None),
                    },
                ),
                (
                    SharedString::from("edit"),
                    vec![3],
                    GroupLine {
                        icon: IconName::FileCode,
                        verb: "Edited".into(),
                        object: Object::Note("1 file".into()),
                        counts: None,
                        end: End::Took(None),
                    },
                ),
            ]
        });
        CachedLog {
            range: 0..count,
            live: false,
            open,
            all: !grouped,
            failed_only: false,
            failed_count: 0,
            stopped: false,
            run_stopped: false,
            waiting: false,
            last_of_turn: false,
            has_running: false,
            dirty: false,
            steps,
            title: "Worked".into(),
            rest: String::new(),
            groups,
            chips: Vec::new(),
        }
    }

    #[test]
    fn resolve_path_joins_relative_paths_against_session_cwd() {
        let cwd = Path::new("/repo/project");
        assert_eq!(resolve_path(PathBuf::from("layout.py"), cwd), PathBuf::from("/repo/project/layout.py"));
        assert_eq!(resolve_path(PathBuf::from("src/layout.py"), cwd), PathBuf::from("/repo/project/src/layout.py"));
        assert_eq!(resolve_path(PathBuf::from(""), cwd), PathBuf::from(""));
        assert_eq!(resolve_path(PathBuf::from("layout.py"), Path::new("")), PathBuf::from("layout.py"));

        let abs = std::env::temp_dir().join("layout.py");
        assert_eq!(resolve_path(abs.clone(), cwd), abs);
    }

    #[test]
    fn step_file_range_uses_full_line_span_for_single_file_read_or_edit() {
        assert_eq!(step_file_range(&dummy_step(Some("lines 38\u{2013}52")), 1), Some((38, 52)));
        assert_eq!(step_file_range(&dummy_step(Some("lines 1,200\u{2013}1,350")), 1), Some((1200, 1350)));
        assert_eq!(step_file_range(&dummy_step(Some("line 12")), 1), Some((12, 12)));
        assert_eq!(step_file_range(&dummy_step(Some("whole file")), 1), None);
        assert_eq!(step_file_range(&dummy_step(None), 1), None);
        // Explicit `step.range` (e.g. from an edit preview) applies when single-file.
        let mut edited = dummy_step(None);
        edited.range = Some((40, 55));
        assert_eq!(step_file_range(&edited, 1), Some((40, 55)));
        assert_eq!(step_file_range(&edited, 2), None);
        // Multi-file steps open each chip without applying another file's line range.
        assert_eq!(step_file_range(&dummy_step(Some("lines 38\u{2013}52")), 2), None);
    }

    #[test]
    fn folded_log_stays_a_single_list_row() {
        let log = dummy_cached_log(200, false, false);
        let mut rows = Vec::new();
        expand_log_rows(3, From::Shown, 1, &log, &HashSet::new(), &mut rows);
        assert_eq!(rows, vec![ViewRow::Chat(3)]);
    }

    #[test]
    fn open_long_log_virtualizes_every_step_into_its_own_row() {
        let log = dummy_cached_log(200, true, false);
        let mut rows = Vec::new();
        expand_log_rows(2, From::Shown, 10, &log, &HashSet::new(), &mut rows);
        // 1 header + 200 individual step rows + 1 footer ("Show by kind").
        assert_eq!(rows.len(), 202);
        assert_eq!(rows[0], ViewRow::LogHeader { row_ix: 2, from: From::Shown, start: 10 });
        assert_eq!(
            rows[1],
            ViewRow::LogStep {
                row_ix: 2,
                from: From::Shown,
                start: 10,
                step_ix: 0,
                indented: false,
                first_in_rail: true,
                last_in_rail: false,
            }
        );
        assert_eq!(
            rows[200],
            ViewRow::LogStep {
                row_ix: 2,
                from: From::Shown,
                start: 10,
                step_ix: 199,
                indented: false,
                first_in_rail: false,
                last_in_rail: true,
            }
        );
        assert_eq!(rows[201], ViewRow::LogFooter { row_ix: 2, from: From::Shown, start: 10 });
        assert!(!rows[0].is_log_continuation());
        assert!(rows[1].is_log_continuation());
        assert!(rows[201].is_log_continuation());
    }

    #[test]
    fn grouped_log_expands_opened_group_and_flattens_singletons() {
        let mut log = dummy_cached_log(15, true, true);
        log.steps[14].end = End::Running;
        let open_groups = HashSet::from([(From::Shown, 5, SharedString::from("read"))]);
        let mut rows = Vec::new();
        expand_log_rows(1, From::Shown, 5, &log, &open_groups, &mut rows);
        assert_eq!(
            rows,
            vec![
                ViewRow::LogHeader { row_ix: 1, from: From::Shown, start: 5 },
                ViewRow::LogGroup { row_ix: 1, from: From::Shown, start: 5, group_ix: 0, first_in_rail: true, last_in_rail: false },
                ViewRow::LogStep {
                    row_ix: 1,
                    from: From::Shown,
                    start: 5,
                    step_ix: 0,
                    indented: true,
                    first_in_rail: false,
                    last_in_rail: false
                },
                ViewRow::LogStep {
                    row_ix: 1,
                    from: From::Shown,
                    start: 5,
                    step_ix: 1,
                    indented: true,
                    first_in_rail: false,
                    last_in_rail: false
                },
                ViewRow::LogStep {
                    row_ix: 1,
                    from: From::Shown,
                    start: 5,
                    step_ix: 2,
                    indented: true,
                    first_in_rail: false,
                    last_in_rail: false
                },
                // Singleton group flattens to an unindented step.
                ViewRow::LogStep {
                    row_ix: 1,
                    from: From::Shown,
                    start: 5,
                    step_ix: 3,
                    indented: false,
                    first_in_rail: false,
                    last_in_rail: false
                },
                // Running step trails after groups.
                ViewRow::LogStep {
                    row_ix: 1,
                    from: From::Shown,
                    start: 5,
                    step_ix: 14,
                    indented: false,
                    first_in_rail: false,
                    last_in_rail: true
                },
                ViewRow::LogFooter { row_ix: 1, from: From::Shown, start: 5 },
            ]
        );
    }

    #[test]
    fn failure_preview_trims_and_caps_lines_and_width() {
        use super::{FAILED_LINES, MAX_FAILED_LINE_CHARS, failure_preview};

        assert_eq!(failure_preview("   \n\t\n  "), (Vec::<String>::new(), false));

        let (lines, cut) = failure_preview("\nregex parse error:\n  invalid escape\r\n\n");
        assert_eq!(lines, vec!["regex parse error:", "  invalid escape"]);
        assert!(!cut);

        let many = (1..=FAILED_LINES + 3).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let (lines, cut) = failure_preview(&many);
        assert_eq!(lines.len(), FAILED_LINES);
        assert_eq!(lines[0], "line 1");
        assert_eq!(lines[FAILED_LINES - 1], format!("line {FAILED_LINES}"));
        assert!(cut);

        let wide = "x".repeat(MAX_FAILED_LINE_CHARS + 20);
        let (lines, cut) = failure_preview(&wide);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('\u{2026}'));
        assert_eq!(lines[0].chars().count(), MAX_FAILED_LINE_CHARS + 1);
        assert!(cut);

        let multibyte = "\u{00e9}".repeat(MAX_FAILED_LINE_CHARS + 5);
        let (lines, cut) = failure_preview(&multibyte);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('\u{2026}'));
        assert_eq!(lines[0].chars().count(), MAX_FAILED_LINE_CHARS + 1);
        assert!(cut);
    }

    #[test]
    fn failed_only_filter_surfaces_only_failed_steps_from_folded_groups() {
        let mut log = dummy_cached_log(15, true, true);
        log.steps[1].end = End::Failed(None);
        log.steps[9].end = End::Failed(Some("exit 101".into()));
        log.failed_count = 2;
        log.failed_only = true;
        let mut rows = Vec::new();
        expand_log_rows(4, From::Shown, 2, &log, &HashSet::new(), &mut rows);
        assert_eq!(
            rows,
            vec![
                ViewRow::LogHeader { row_ix: 4, from: From::Shown, start: 2 },
                ViewRow::LogStep {
                    row_ix: 4,
                    from: From::Shown,
                    start: 2,
                    step_ix: 1,
                    indented: false,
                    first_in_rail: true,
                    last_in_rail: false,
                },
                ViewRow::LogStep {
                    row_ix: 4,
                    from: From::Shown,
                    start: 2,
                    step_ix: 9,
                    indented: false,
                    first_in_rail: false,
                    last_in_rail: true,
                },
                ViewRow::LogFooter { row_ix: 4, from: From::Shown, start: 2 },
            ]
        );
    }

    #[test]
    fn short_log_with_mixed_failed_and_ok_steps_includes_footer() {
        let mut log = dummy_cached_log(3, true, false);
        log.steps[1].end = End::Failed(None);
        log.failed_count = 1;
        let mut rows = Vec::new();
        expand_log_rows(0, From::Shown, 0, &log, &HashSet::new(), &mut rows);
        assert!(matches!(rows.last(), Some(ViewRow::LogFooter { .. })));

        // When every step in a short non-filtered log failed, omit the redundant filter footer.
        let mut all_failed = dummy_cached_log(1, true, false);
        all_failed.steps[0].end = End::Failed(None);
        all_failed.failed_count = 1;
        let mut single_rows = Vec::new();
        expand_log_rows(0, From::Shown, 0, &all_failed, &HashSet::new(), &mut single_rows);
        assert!(!matches!(single_rows.last(), Some(ViewRow::LogFooter { .. })));
    }

    #[test]
    fn single_thought_log_is_detected_only_for_one_finished_thought() {
        let mut log = dummy_cached_log(1, true, false);
        log.steps[0].kind = super::thought::ID;
        log.steps[0].end = End::Took(Some(std::time::Duration::from_secs(4)));
        assert!(log.is_single_thought());

        log.steps[0].end = End::Running;
        assert!(!log.is_single_thought(), "streaming thought still shows its Thinking line");

        let mut two = dummy_cached_log(2, true, false);
        two.steps[0].kind = super::thought::ID;
        two.steps[1].kind = super::thought::ID;
        assert!(!two.is_single_thought());
    }

    #[test]
    fn chevrons_stay_stable_whenever_any_step_can_open() {
        let mut log = dummy_cached_log(2, true, false);
        assert!(log.has_chevrons(), "expandable steps always reserve a chevron column");

        for step in &mut log.steps {
            step.opens = false;
        }
        assert!(!log.has_chevrons());

        log.failed_only = true;
        assert!(log.has_chevrons(), "failed-filtered logs also keep the chevron column");
        log.failed_only = false;

        log.steps[1].opens = true;
        assert!(log.has_chevrons());
    }
}
