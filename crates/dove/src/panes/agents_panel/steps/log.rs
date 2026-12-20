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
    time::{Duration, SystemTime},
};

use dove_agents::{GuardFiring, Item, ItemId};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    At, Badge, Body, End, Facts, GroupLine, LONG, Object, Step, Tone, agents, console, group_line, groups, guard, header, icon_size, kind,
    paused_header, span_until, steps, thought, took_label,
};
use crate::{
    kit::{Control as _, role_icon},
    panes::{
        PaneDeps,
        agents_panel::{
            chat::{From, Row},
            task_view::{TaskView, turn_runs},
        },
    },
    theme::{Tokens, with_alpha},
};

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
                    out.push(ViewRow::LogStep { row_ix, from, start, step_ix, indented: false, first_in_rail: false, last_in_rail: false });
                }
            }
        }
        None => {
            for step_ix in 0..log.steps.len() {
                out.push(ViewRow::LogStep { row_ix, from, start, step_ix, indented: false, first_in_rail: false, last_in_rail: false });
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
    if log.live || log.steps.len() >= LONG || log.stopped {
        out.push(ViewRow::LogFooter { row_ix, from, start });
    }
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
        let open = toggled.unwrap_or(live || stopped || waiting);
        let turn_end = range.end.checked_sub(1).and_then(|last| items.get(last)).and_then(|item| session.turn_end(item.id()));
        let took = span_until(items, session.times(), range.clone(), live, paused_since.unwrap_or_else(SystemTime::now), turn_end);
        let (title, rest) =
            if paused_since.is_some() { paused_header(&steps, items, open, took) } else { header(&steps, items, live, open, took) };
        let folded = (open && steps.len() >= LONG && !all).then(|| {
            // By kind, thoughts stay out (frame cell 33): "Show all" has them.
            groups(&steps, items)
                .into_iter()
                .filter(|group| &*group.key != thought::ID)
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
        let toggled = self.logs_toggled.get(&key).copied();
        let needs_build = match self.log_cache.get(&key) {
            None => true,
            Some(cached) => {
                cached.dirty
                    || cached.range != range
                    || cached.live != live
                    || cached.all != all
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
        if paused_since.is_some() {
            paused_header(&cached.steps, items, cached.open, took)
        } else {
            header(&cached.steps, items, cached.live, cached.open, took)
        }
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
        let default_open = live || cached.stopped || waiting;
        let label = format!("{title}{rest}");
        let hover = t.veil(0x0d);
        let key = (from, start);
        let log_chev_id = SharedString::from(format!("chat-log-chev-{}-{start}", super::from_id(from)));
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
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(rest)))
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
        match self.log_head_element(from, start, t, cx) {
            Some((head, _)) => head.into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// One step row inside an open virtualized work log ([`ViewRow::LogStep`]).
    #[allow(clippy::too_many_arguments)] // Renders one virtualized rail step with its position flags and GPUI context.
    pub(in crate::panes::agents_panel) fn render_log_step_row(
        &self,
        from: From,
        start: usize,
        step_ix: usize,
        indented: bool,
        first_in_rail: bool,
        last_in_rail: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(cached) = self.log_cache.get(&(from, start)) else {
            return div().into_any_element();
        };
        let Some(step) = cached.steps.get(step_ix) else {
            return div().into_any_element();
        };
        if cached.live && self.log_paused_since(from, cached.live, cx).is_none() {
            self.redraw_in(Duration::from_secs(1), cx);
        }
        let chevrons =
            cached.groups.is_some() || cached.steps.iter().any(|step| step.opens && self.open_steps.contains(&(from, step.item)));
        let open = step.opens && self.open_steps.contains(&(from, step.item));
        let body_item = (open || step.shows_body)
            .then(|| self.source(from, cx).and_then(|source| source.read(cx).items().get(step.item).cloned()))
            .flatten();
        // Refresh elapsed time for a currently running timed step without
        // recomputing the rest of the log.
        let mut live_step;
        let step_ref = if step.end == End::Running && kind(step.kind).timed() {
            live_step = step.clone();
            if let Some(source) = self.source(from, cx) {
                let session = source.read(cx);
                if let Some(Item::Tool(call)) = session.items().get(step.item) {
                    live_step.time = session
                        .ran_from(&call.id)
                        .or_else(|| session.times().get(step.item).copied())
                        .and_then(|started| SystemTime::now().duration_since(started).ok());
                }
            }
            &live_step
        } else {
            step
        };
        let inner = self.render_log_step(step_ref, from, chevrons, body_item.as_ref(), t, cx);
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
        let Some((range, live, stopped, run_stopped, step_count, all)) = self
            .log_cache
            .get(&key)
            .map(|cached| (cached.range.clone(), cached.live, cached.stopped, cached.run_stopped, cached.steps.len(), cached.all))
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
        if step_count >= LONG {
            let label = if all { "Show by kind".to_string() } else { format!("Show all {step_count} steps") };
            footer = footer.child(
                div().w_full().pt(px(8.)).pl(px(21.)).child(
                    div()
                        .id(SharedString::from(format!("chat-log-all-{}-{start}", super::from_id(from))))
                        .control(accesskit::Role::Button, label.clone(), t)
                        .text_size(px(11.5))
                        .text_color(t.blue)
                        .cursor_pointer()
                        .hover(|this| this.underline())
                        .child(SharedString::from(label))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_all(key, cx))),
                ),
            );
        }
        footer.children(stop_card.map(|card| div().w_full().pt(px(8.)).child(card))).into_any_element()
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
        let open = step.opens && self.open_steps.contains(&(from, step.item));
        let chevron = (chevrons && step.opens).then(|| crate::motion::chevron(at.id("chev"), open, 12., t.text_faint));
        let object = if open { step.opened.as_ref().unwrap_or(&step.object) } else { &step.object };
        let line = step_line(step, object, chevrons, chevron, Some(at), t, cx);
        let line = if step.opens {
            let hover = t.veil(0x0d);
            let item = step.item;
            line.id(at.id("step"))
                .control(accesskit::Role::Button, step_label(step), t)
                .aria_expanded(open)
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_step(from, item, cx)))
                .into_any_element()
        } else {
            line.into_any_element()
        };
        let indent = (if chevrons { 21. } else { 0. }) + icon_size(step.icon) + 9.;
        let body = body_item.filter(|_| open || step.shows_body).and_then(|item| {
            let body = Body { at, indent, view: self, t };
            let inner = match item {
                Item::Thinking { text, .. } => Some(thought::body(text, step, &body, self.thought_texts.get(&(from, step.item)), cx)),
                Item::Tool(call) => kind(step.kind).body(call, step, &body, cx),
                _ => None,
            }?;
            Some(if open { crate::motion::pop_in(at.id("body"), inner, -3., cx) } else { inner })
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
        };
        let hover = t.veil(0x0d);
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
        self.refresh_log_entry(key, cx);
        let row_ix = self.rows.iter().position(|row| matches!(row, Row::Log { from, range, .. } if (*from, range.start) == key));
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key) || row_ix == Some(vr.chat_row()));
        cx.notify();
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
                let state = thought::text_state(&text, cx);
                self.thought_texts.insert((from, item), state);
            }
        }
        self.remeasure_step(from, item);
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
        if !self.all_steps.remove(&key) {
            self.all_steps.insert(key);
        }
        self.refresh_log_entry(key, cx);
        self.sync_view_rows_with(|vr| vr.log_key() == Some(key));
        cx.notify();
    }

    /// Recompute the single cached log entry `key` after its toggle state
    /// (`logs_toggled` or `all_steps`) changed.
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
    /// virtualized list row (and any sibling rail rows if its log has no
    /// groups, since toggling the first/last open step toggles chevron column
    /// width).
    fn remeasure_step(&mut self, from: From, item: usize) {
        let log_key = self.rows.iter().find_map(|row| match row {
            Row::Log { from: at, range, .. } if *at == from && (range.contains(&item) || range.start == item) => Some((*at, range.start)),
            _ => None,
        });
        let Some(log_key) = log_key else { return };
        let grouped = self.log_cache.get(&log_key).is_some_and(|cached| cached.groups.is_some());
        if grouped {
            if let Some(step_ix) = self.log_cache.get(&log_key).and_then(|cached| cached.steps.iter().position(|step| step.item == item))
                && let Some(list_ix) = self.view_rows.iter().position(|row| {
                    matches!(row, ViewRow::LogStep { from: at, start, step_ix: at_step, .. } if (*at, *start) == log_key && *at_step == step_ix)
                })
            {
                self.list.remeasure_items(list_ix..list_ix + 1);
            }
            return;
        }
        if let Some(first) =
            self.view_rows.iter().position(|row| matches!(row, ViewRow::LogStep { from: at, start, .. } if (*at, *start) == log_key))
            && let Some(last) =
                self.view_rows.iter().rposition(|row| matches!(row, ViewRow::LogStep { from: at, start, .. } if (*at, *start) == log_key))
        {
            self.list.remeasure_items(first..last + 1);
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
                .border_color(t.veil(0x14))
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
        .children(step.time.filter(|_| !running).map(|time| time_view(took_label(time), t)))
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
        .bg(t.veil(0x0f))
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
    let hover = t.veil(0x1a);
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
    let hover = t.veil(0x14);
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
            .bg(t.veil(0x0f))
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

/// The right side: one of the six ends.
fn end_view(end: &End, t: &Tokens) -> Option<AnyElement> {
    Some(match end {
        End::Running => div().flex_none().child(crate::kit::spinner(13., t.blue)).into_any_element(),
        End::Took(Some(took)) => {
            div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(SharedString::from(took_label(*took))).into_any_element()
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
}
