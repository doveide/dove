//! The running-agents popover (design/dove-running-agents-ivory.png, frame
//! 16919): the glass list that rises from the dock's agent stack with every
//! session in the store's order, its status (or a Review button when it
//! needs you, or Resume when dove's closing interrupted it: one action for
//! the session and its workers), what it last did, its cost, time and
//! context. A lead's
//! workers follow it as rows of their own (see [`super::workers`]): running,
//! then waiting, then done, nested under the agent that started them;
//! finished ones fade, and fold into "N finished" once the lead is idle.
//! The header sums the sessions and their workers up and links to the
//! manager; the footer starts a new agent.
//!
//! The workspace builds one per opening and listens for
//! [`AgentsPopoverEvent`]s, dropping the popover after any of them. Esc and
//! clicks outside play the exit animation first, then emit
//! [`AgentsPopoverEvent::Dismissed`].

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{Status, Subagent};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use crate::{
    actions::{NewAgent, binding_chips},
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    chrome::{
        agent_stack::{
            activity_label, activity_line, agent_logo, context_bar, ease_out_cubic, format_cost, format_elapsed,
            format_tokens, resume_pill, session_color, status_pill, total_tokens, worker_logo,
        },
        flight_bar::key_chip,
        workers::{self, Phase, WorkerChip, WorkerRow},
    },
    motion::{self, Flip},
    theme::{Tokens, tokens},
};

#[derive(Clone)]
pub enum AgentsPopoverEvent {
    /// Focus this session's agent block (opening it if needed).
    OpenSession(Entity<AgentSession>),
    /// A worker row: focus its lead's block and show that worker (`worker`
    /// is its [`Subagent::name`]).
    OpenWorker { session: Entity<AgentSession>, worker: Arc<str> },
    /// "New agent": what the New agent binding (Ctrl+Shift+A) does.
    NewAgent,
    /// "Manage": open the agents manager.
    OpenManager,
    /// Esc or a click outside, after the exit animation.
    Dismissed,
}

/// The design's popover: 460 wide, 8 padding, 2 between lines.
const WIDTH: f32 = 460.;
const PAD: f32 = 8.;
/// Rows listed (sessions, their workers and "N finished" lines); the rest
/// are counted with a link to the manager.
const MAX_ROWS: usize = 9;
const ROW_HEIGHT: f32 = 52.;
/// How far each level of nesting below the lead's own workers moves in.
const INDENT: f32 = 20.;
/// The "N finished" line, as high as the "more" link.
const FINISHED_HEIGHT: f32 = 26.;
/// A finished worker's row fades to this.
const DONE_OPACITY: f32 = 0.55;
const LOGO: f32 = 30.;
/// The status dot on a row's logo, ringed in the popover colour.
const STATUS_DOT: f32 = 10.;
const CTX_WIDTH: f32 = 28.;
/// Gap between the popover and the dock bar; the caret sits in it.
const BAR_GAP: f32 = 10.;
const CARET_WIDTH: f32 = 12.;
const CARET_HEIGHT: f32 = 7.;
const EDGE_MARGIN: f32 = 8.;
/// The popover rises from this far below its resting place.
const RISE: f32 = 14.;
const FADE_IN: Duration = Duration::from_millis(140);
const EXIT: Duration = Duration::from_millis(120);
const ROW_IN: Duration = Duration::from_millis(160);
/// Status pills cross-fade over this long.
const PILL_FADE: Duration = Duration::from_millis(200);
/// Elapsed times tick once a second while the popover is open and an
/// agent works; an idle session's time stands at its last activity.
const TICK: Duration = Duration::from_secs(1);

/// What the pointer or keyboard is on: a row by its index in
/// [`AgentsPopover::actions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Row(usize),
}

/// What a row does when chosen.
#[derive(Clone)]
enum RowAction {
    Session(Entity<AgentSession>),
    Worker(Entity<AgentSession>, Arc<str>),
    /// Fold or unfold the session's finished workers.
    Finished(EntityId),
}

/// A line of the list before its elements are built: only the first
/// [`MAX_ROWS`] are.
enum Plan {
    Session { session: usize, running: usize },
    Worker { session: usize, row: WorkerRow },
    Finished { session: usize, count: usize, open: bool },
}

/// The pill a row shows, and the one it is fading from.
struct PillState {
    label: &'static str,
    color: Hsla,
    previous: Option<(&'static str, Hsla)>,
    generation: u64,
    changed_at: Instant,
}

/// One session or worker, read out of the store before any listener is
/// built.
struct RowData {
    /// Unique among the rows and stable across frames: element ids, pills.
    key: u64,
    action: RowAction,
    /// Where its Review button goes: the lead's block.
    session: Entity<AgentSession>,
    logo: AnyElement,
    status_color: Hsla,
    title: SharedString,
    /// The role chip after the title.
    tag: Option<SharedString>,
    label: &'static str,
    line: SharedString,
    cost: Option<SharedString>,
    elapsed: Option<SharedString>,
    context: Option<f32>,
    needs_you: bool,
    /// The session waits to be resumed: Resume instead of its pill (a
    /// lead's row only: its workers go on with it).
    resume: bool,
    indent: f32,
    /// A finished worker: drawn faded.
    done: bool,
}

enum Line {
    Row(RowData),
    Finished { key: u64, session: EntityId, count: usize, open: bool },
}

/// The header's summary, rebuilt only when its numbers change.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SummaryKey {
    running: usize,
    cents: i64,
    tokens: u64,
}

pub struct AgentsPopover {
    focus_handle: FocusHandle,
    restore_focus: Option<FocusHandle>,
    store: Entity<AgentStore>,
    anchor_x: Pixels,
    highlight: Option<Target>,
    closing: bool,
    close_task: Option<Task<()>>,
    flip: Flip,
    /// Keyed by [`RowData::key`].
    pills: HashMap<u64, PillState>,
    pill_generation: u64,
    observed: HashMap<EntityId, Subscription>,
    /// What each listed row does, in drawing order, as of the last frame.
    actions: Vec<RowAction>,
    /// Sessions whose finished workers the user unfolded.
    expanded: HashSet<EntityId>,
    /// The New agent binding's key chips, e.g. `Ctrl Shift A`.
    new_agent_keys: Vec<SharedString>,
    /// `N running` and `$cost · tok`, for the numbers they were built from.
    summary: Option<(SummaryKey, SharedString, Option<SharedString>)>,
    _tick: Task<()>,
    _store_subscription: Subscription,
}

impl EventEmitter<AgentsPopoverEvent> for AgentsPopover {}

impl Focusable for AgentsPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AgentsPopover {
    /// A popover for the agent stack whose centre is at `anchor_x` (window
    /// coordinates). It takes focus and gives it back when dismissed.
    pub fn new(anchor_x: Pixels, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let restore_focus = window.focused(cx);
        focus_handle.focus(window, cx);
        let store = AgentStore::global(cx);
        let store_subscription = cx.subscribe(&store, |this, _, event: &AgentStoreEvent, cx| {
            if matches!(event, AgentStoreEvent::Changed) {
                this.observe_sessions(cx);
            }
            cx.notify();
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |this, cx| if this.ticking(cx) { cx.notify() }).is_err() {
                    break;
                }
            }
        });
        let new_agent_keys = binding_chips(&cx.key_bindings().borrow(), &NewAgent);
        let mut popover = Self {
            focus_handle,
            restore_focus,
            store,
            anchor_x,
            highlight: None,
            closing: false,
            close_task: None,
            flip: Flip::new(),
            pills: HashMap::new(),
            pill_generation: 0,
            observed: HashMap::new(),
            actions: Vec::new(),
            expanded: HashSet::new(),
            new_agent_keys,
            summary: None,
            _tick: tick,
            _store_subscription: store_subscription,
        };
        popover.observe_sessions(cx);
        popover
    }

    /// Move the caret to a stack that moved (e.g. the bar relaid out).
    pub fn set_anchor_x(&mut self, anchor_x: Pixels, cx: &mut Context<Self>) {
        if self.anchor_x != anchor_x {
            self.anchor_x = anchor_x;
            cx.notify();
        }
    }

    /// Play the exit animation, give focus back, then emit
    /// [`AgentsPopoverEvent::Dismissed`].
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.highlight = None;
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        let exit = motion::duration(EXIT, cx);
        if exit.is_zero() {
            cx.emit(AgentsPopoverEvent::Dismissed);
            return;
        }
        self.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(exit).await;
            let _ = this.update(cx, |_, cx| cx.emit(AgentsPopoverEvent::Dismissed));
        }));
        cx.notify();
    }

    /// Whether a shown time moves: a session works, or a worker of one
    /// has not finished.
    fn ticking(&self, cx: &App) -> bool {
        self.store.read(cx).sessions().iter().any(|session| {
            let session = session.read(cx);
            session.is_working()
                || session.subagents().iter().any(|worker| session.subagent_span(&worker.id).is_some_and(|(_, end)| end.is_none()))
        })
    }

    fn observe_sessions(&mut self, cx: &mut Context<Self>) {
        let sessions: Vec<Entity<AgentSession>> = self.store.read(cx).sessions().to_vec();
        self.observed
            .retain(|id, _| sessions.iter().any(|session| session.entity_id() == *id));
        for session in sessions {
            self.observed
                .entry(session.entity_id())
                .or_insert_with(|| cx.observe(&session, |_, _, cx| cx.notify()));
        }
    }

    /// Emit `event` for something the workspace acts on (and focuses).
    fn activate(&mut self, event: AgentsPopoverEvent, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.restore_focus = None;
        cx.emit(event);
    }

    fn open_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(action) = self.actions.get(ix).cloned() {
            self.choose(action, cx);
        }
    }

    fn choose(&mut self, action: RowAction, cx: &mut Context<Self>) {
        match action {
            RowAction::Session(session) => self.activate(AgentsPopoverEvent::OpenSession(session), cx),
            RowAction::Worker(session, worker) => self.activate(AgentsPopoverEvent::OpenWorker { session, worker }, cx),
            RowAction::Finished(session) => self.toggle_finished(session, cx),
        }
    }

    /// Fold or unfold `session`'s finished workers.
    fn toggle_finished(&mut self, session: EntityId, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if !self.expanded.remove(&session) {
            self.expanded.insert(session);
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let rows = self.actions.len();
        let current = self.highlight.map(|Target::Row(ix)| ix);
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(window, cx),
            "down" if rows > 0 => {
                let next = current.map_or(0, |ix| (ix + 1).min(rows - 1));
                self.highlight = Some(Target::Row(next));
                cx.notify();
            }
            "up" if rows > 0 => {
                let next = current.map_or(rows - 1, |ix| ix.saturating_sub(1));
                self.highlight = Some(Target::Row(next));
                cx.notify();
            }
            "enter" => {
                if let Some(Target::Row(ix)) = self.highlight {
                    self.open_row(ix, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// `N running` and `$cost · tok` (or just the tokens before any cost is
    /// known), rebuilt only when the numbers change.
    fn summary(&mut self, running: usize, cost: f64, tokens: u64) -> (SharedString, Option<SharedString>) {
        let key = SummaryKey {
            running,
            cents: (cost * 100.).round() as i64,
            tokens,
        };
        if let Some((cached, count, usage)) = &self.summary
            && *cached == key
        {
            return (count.clone(), usage.clone());
        }
        let count = SharedString::from(format!("{running} running"));
        let usage = match (key.cents != 0, tokens > 0) {
            (true, true) => Some(format!("{} · {} tok", format_cost(cost), format_tokens(tokens)).into()),
            (true, false) => Some(format_cost(cost)),
            (false, true) => Some(format!("{} · {} tok", format_cost(0.), format_tokens(tokens)).into()),
            (false, false) => None,
        };
        self.summary = Some((key, count.clone(), usage.clone()));
        (count, usage)
    }

    /// The row's pill, cross-fading from the previous one when it changed.
    fn pill(&mut self, id: u64, label: &'static str, color: Hsla, now: Instant, fade: Duration, t: &Tokens) -> AnyElement {
        let state = self.pills.entry(id).or_insert(PillState {
            label,
            color,
            previous: None,
            generation: 0,
            changed_at: now,
        });
        if state.label != label || state.color != color {
            self.pill_generation += 1;
            state.previous = Some((state.label, state.color));
            state.label = label;
            state.color = color;
            state.generation = self.pill_generation;
            state.changed_at = now;
        }
        if state.previous.is_some() && (fade.is_zero() || now.duration_since(state.changed_at) >= fade) {
            state.previous = None;
        }
        let Some((old_label, old_color)) = state.previous else {
            return status_pill(label, color, t).into_any_element();
        };
        let generation = state.generation;
        div()
            .relative()
            .flex_none()
            .child(status_pill(label, color, t).with_animation(
                ElementId::NamedInteger("agents-pill-in".into(), generation),
                Animation::new(fade),
                |pill, p| pill.opacity(ease_out_cubic(p)),
            ))
            .child(
                status_pill(old_label, old_color, t)
                    .absolute()
                    .top_0()
                    .right_0()
                    .with_animation(
                        ElementId::NamedInteger("agents-pill-out".into(), generation),
                        Animation::new(fade),
                        |pill, p| pill.opacity(1. - ease_out_cubic(p)),
                    ),
            )
            .into_any_element()
    }

    /// Highlight row `ix` while the pointer is on it.
    fn hover_row(&self, ix: usize, cx: &Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovering: &bool, _, cx| {
            if this.closing {
                return;
            }
            if *hovering {
                this.highlight = Some(Target::Row(ix));
            } else if this.highlight == Some(Target::Row(ix)) {
                this.highlight = None;
            } else {
                return;
            }
            cx.notify();
        })
    }

    fn render_row(&mut self, ix: usize, row: RowData, now: Instant, fade: Duration, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.highlight == Some(Target::Row(ix));
        let key = row.key;

        let logo = div()
            .relative()
            .flex_none()
            .size(px(LOGO))
            .child(row.logo)
            .child(
                div()
                    .absolute()
                    .right(px(-1.))
                    .bottom(px(-1.))
                    .size(px(STATUS_DOT))
                    .rounded_full()
                    .bg(row.status_color)
                    .border_2()
                    .border_color(t.panel_bg),
            );

        // The title, then the role chip (the frame's `tag`: 1px 7px, 6px
        // corners, mono 11 on the raised fill).
        let tag = row.tag.map(|tag| {
            div()
                .flex_none()
                .px(px(7.))
                .py(px(1.))
                .rounded(px(6.))
                .bg(t.raised_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(11.))
                .whitespace_nowrap()
                .text_color(t.text_secondary)
                .child(tag)
        });
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(t.ui_size)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(row.title),
                    )
                    .children(tag),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(row.line),
            );

        // An agent waiting on you gets Review instead of its pill: the
        // answers are in its lead's block (a worker's approval docks there).
        let badge = if row.needs_you {
            let session = row.session.clone();
            let hover = t.warning.opacity(0.88);
            h_flex()
                .id(("agents-popover-review", key))
                .flex_none()
                .px(px(10.))
                .py(px(3.))
                .rounded(px(8.))
                .bg(t.warning)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .text_size(t.status_size)
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .text_color(t.on_primary)
                .child("Review")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.activate(AgentsPopoverEvent::OpenSession(session.clone()), cx);
                }))
                .into_any_element()
        } else if row.resume {
            let session = row.session.clone();
            resume_pill(("agents-popover-resume", key), t)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    session.update(cx, |session, cx| session.resume(cx));
                    cx.notify();
                }))
                .child(crate::panes::agent::guard_probe("popover-resume"))
                .into_any_element()
        } else {
            self.pill(key, row.label, row.status_color, now, fade, t)
        };

        let meta = h_flex()
            .flex_none()
            .gap(px(6.))
            .font_family(t.mono_font.clone())
            .text_size(px(11.))
            .text_color(t.text_secondary)
            .children(row.cost)
            .children(row.elapsed.map(|elapsed| div().text_color(t.text_muted).child(elapsed)))
            .child(context_bar(("agents-popover-ctx", key), row.context, CTX_WIDTH, t));

        let action = row.action;
        let rest = if row.needs_you { t.warning.opacity(0.094) } else { t.accent_tint.opacity(0.) };
        let lit = t.accent_tint;
        let element = h_flex()
            .id(("agents-popover-row", key))
            .w_full()
            .h(px(ROW_HEIGHT))
            .pl(px(10. + row.indent))
            .pr(px(10.))
            .gap(px(10.))
            .rounded(px(10.))
            .cursor_pointer()
            .child(logo)
            .child(text)
            .child(
                v_flex()
                    .flex_none()
                    .items_end()
                    .gap(px(4.))
                    .child(badge)
                    .child(meta),
            )
            .on_hover(self.hover_row(ix, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.choose(action.clone(), cx);
            }))
            .with_spring(
                ("agents-popover-row-hover", key),
                SpringAnimation::new(motion::spring_move()).to(highlighted),
                move |row, phase| row.bg(phase.interpolate_clamped(rest, lit)),
            )
            .with_spring(
                ("agents-popover-row-fade", key),
                SpringAnimation::new(motion::spring_move()).to(if row.done { DONE_OPACITY } else { 1f32 }),
                |row, opacity| row.map_element(|row| row.opacity(opacity.clamp(0., 1.))),
            );
        self.flip.animate(("agents-popover-flip", key), element, cx)
    }

    /// "N finished": a session's finished workers, folded; a click unfolds
    /// them (and folds them again).
    fn render_finished(&mut self, ix: usize, key: u64, session: EntityId, count: usize, open: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let highlighted = self.highlight == Some(Target::Row(ix));
        let (rest, lit) = (t.hover_bg.opacity(0.), t.hover_bg);
        let element = h_flex()
            .id(("agents-popover-finished", key))
            .w_full()
            .h(px(FINISHED_HEIGHT))
            .px(px(10.))
            .gap(px(6.))
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(t.text_muted)
            .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)))
            .child(SharedString::from(format!("{count} finished")))
            .on_hover(self.hover_row(ix, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.toggle_finished(session, cx);
            }))
            .with_spring(
                ("agents-popover-finished-hover", key),
                SpringAnimation::new(motion::spring_move()).to(highlighted),
                move |line, phase| line.bg(phase.interpolate_clamped(rest, lit)),
            );
        self.flip.animate(("agents-popover-flip", key), element, cx)
    }
}

impl Render for AgentsPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let now = Instant::now();
        let fade = motion::duration(PILL_FADE, cx);
        let viewport = window.viewport_size();
        let width = WIDTH.min(viewport.width.as_f32() - 2. * EDGE_MARGIN).max(0.);
        let anchor = self.anchor_x.as_f32();
        let left = (anchor - width / 2.)
            .min(viewport.width.as_f32() - width - EDGE_MARGIN)
            .max(EDGE_MARGIN);
        let caret_x = (anchor - left - CARET_WIDTH / 2.).clamp(16., (width - 16. - CARET_WIDTH).max(16.));
        let bottom = (t.dock_bar_bottom + t.dock_bar_height).as_f32() + BAR_GAP;

        // Read everything out of the store first; listeners need `cx` mutably.
        let (entries, more, running, tokens_used, total_cost) = {
            let store = self.store.read(cx);
            let sessions = store.sessions();
            self.expanded
                .retain(|id| sessions.iter().any(|session| session.entity_id() == *id));
            let mut running = 0;
            let mut tokens_used = 0;
            let mut plan: Vec<Plan> = Vec::new();
            for (ix, entity) in sessions.iter().enumerate() {
                let session = entity.read(cx);
                if matches!(session.status(), Status::Working | Status::Starting | Status::NeedsYou) {
                    running += 1;
                }
                // Each agent reports its own usage: the header adds the
                // workers' to their lead's.
                tokens_used += total_tokens(session.usage());
                for worker in session.subagents() {
                    tokens_used += total_tokens(&worker.usage);
                }
                // Finished workers fold once the lead is idle, unless unfolded.
                let idle = !session.is_working();
                let open = self.expanded.contains(&entity.entity_id());
                let mut list = workers::workers(session.subagents(), session.messages(), idle);
                let finished = list.finished;
                if open && finished > 0 {
                    list = workers::workers(session.subagents(), session.messages(), false);
                }
                running += list.running;
                plan.push(Plan::Session {
                    session: ix,
                    running: list.running,
                });
                plan.extend(list.rows.into_iter().map(|row| Plan::Worker { session: ix, row }));
                if finished > 0 {
                    plan.push(Plan::Finished {
                        session: ix,
                        count: finished,
                        open,
                    });
                }
            }
            // Agents past the listed rows, for the manager link.
            let more: usize = plan
                .iter()
                .skip(MAX_ROWS)
                .map(|line| match line {
                    Plan::Finished { count, .. } => *count,
                    Plan::Session { .. } | Plan::Worker { .. } => 1,
                })
                .sum();
            plan.truncate(MAX_ROWS);
            let entries: Vec<Line> = plan
                .into_iter()
                .map(|line| match line {
                    Plan::Session { session, running } => {
                        let entity = &sessions[session];
                        Line::Row(lead_row(entity, running, now, &t, cx))
                    }
                    Plan::Worker { session, row } => {
                        let entity = &sessions[session];
                        Line::Row(worker_row(entity, row, now, &t, cx))
                    }
                    Plan::Finished { session, count, open } => {
                        let id = sessions[session].entity_id();
                        Line::Finished {
                            key: keyed(id, "finished"),
                            session: id,
                            count,
                            open,
                        }
                    }
                })
                .collect();
            (entries, more, running, tokens_used, store.total_cost(cx))
        };
        let (running_label, usage_label) = self.summary(running, total_cost, tokens_used);

        let line_key = |line: &Line| match line {
            Line::Row(row) => row.key,
            Line::Finished { key, .. } => *key,
        };
        let keys: Vec<ElementId> = entries
            .iter()
            .map(|line| ElementId::from(("agents-popover-flip", line_key(line))))
            .collect();
        self.flip.retain(|key| keys.contains(key));
        self.pills
            .retain(|key, _| entries.iter().any(|line| line_key(line) == *key));
        self.actions = entries
            .iter()
            .map(|line| match line {
                Line::Row(row) => row.action.clone(),
                Line::Finished { session, .. } => RowAction::Finished(*session),
            })
            .collect();
        if self.highlight.is_some_and(|Target::Row(ix)| ix >= entries.len()) {
            self.highlight = None;
        }

        // Agents · N running · $cost · tok ......... Manage
        let manage_hover = t.accent_tint;
        let header = h_flex()
            .w_full()
            .min_w_0()
            .pt(px(6.))
            .pb(px(8.))
            .px(px(8.))
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child("Agents"),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(running_label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(t.status_size)
                    .text_color(t.text_secondary)
                    .children(usage_label),
            )
            .child(
                div()
                    .id("agents-popover-manage")
                    .flex_none()
                    .px(px(4.))
                    .mr(px(-4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.accent)
                    .hover(move |style| style.bg(manage_hover))
                    .child("Manage")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.activate(AgentsPopoverEvent::OpenManager, cx);
                    })),
            );

        let empty = entries.is_empty();
        let mut lines: Vec<AnyElement> = Vec::with_capacity(entries.len() + 5);
        lines.push(header.into_any_element());
        if empty {
            lines.push(
                v_flex()
                    .w_full()
                    .py(px(18.))
                    .gap(px(6.))
                    .items_center()
                    .child(Icon::new(IconName::Bot).size(px(22.)).text_color(t.text_muted))
                    .child(
                        div()
                            .text_size(t.ui_size)
                            .text_color(t.text_secondary)
                            .child("No agents running"),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child("Start one below."),
                    )
                    .into_any_element(),
            );
        }
        for (ix, line) in entries.into_iter().enumerate() {
            lines.push(match line {
                Line::Row(row) => self.render_row(ix, row, now, fade, &t, cx),
                Line::Finished { key, session, count, open } => {
                    self.render_finished(ix, key, session, count, open, &t, cx)
                }
            });
        }
        let more_hover = t.hover_bg;
        if more > 0 {
            lines.push(
                h_flex()
                    .id("agents-popover-more")
                    .w_full()
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(t.accent)
                    .hover(move |style| style.bg(more_hover))
                    .child(SharedString::from(format!("{more} more in the manager")))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.activate(AgentsPopoverEvent::OpenManager, cx);
                    }))
                    .into_any_element(),
            );
        }
        lines.push(div().w_full().h(px(1.)).flex_none().bg(t.border).into_any_element());

        // + New agent ........ Ctrl Shift A
        let hover_bg = t.hover_bg;
        let footer = h_flex()
            .w_full()
            .min_w_0()
            .pt(px(8.))
            .pb(px(4.))
            .px(px(8.))
            .gap(px(8.))
            .child(
                h_flex()
                    .id("agents-popover-new")
                    .flex_shrink(1.)
                    .min_w_0()
                    .h(px(26.))
                    .px(px(4.))
                    .ml(px(-4.))
                    .gap(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg))
                    .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(t.row_size)
                            .text_color(t.text)
                            .child("New agent"),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.activate(AgentsPopoverEvent::NewAgent, cx);
                    })),
            )
            .child(div().flex_1())
            .children(self.new_agent_keys.iter().map(|key| key_chip(key.clone(), &t)));
        lines.push(footer.into_any_element());

        // Each line enters in turn.
        let lines = lines.into_iter().enumerate().map(|(ix, line)| {
            let delay = motion::stagger(ix, cx);
            let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
            v_flex()
                .relative()
                .w_full()
                .min_w_0()
                .child(line)
                .with_animation(("agents-popover-line", ix), Animation::new(total), move |line, t| {
                    let progress = ease_out_cubic(motion::delayed(t, delay, total));
                    line.opacity(progress).top(px(4. * (1. - progress)))
                })
        });

        let fill = t.popover_bg;
        let caret = {
            let stroke = t.glass_border;
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let top_left = bounds.origin;
                    let top_right = point(bounds.origin.x + bounds.size.width, bounds.origin.y);
                    let tip = point(
                        bounds.origin.x + bounds.size.width / 2.,
                        bounds.origin.y + bounds.size.height,
                    );
                    let mut shape = PathBuilder::fill();
                    shape.move_to(top_left);
                    shape.line_to(tip);
                    shape.line_to(top_right);
                    shape.close();
                    if let Ok(path) = shape.build() {
                        window.paint_path(path, fill);
                    }
                    let mut edge = PathBuilder::stroke(px(1.));
                    edge.move_to(top_left);
                    edge.line_to(tip);
                    edge.line_to(top_right);
                    if let Ok(path) = edge.build() {
                        window.paint_path(path, stroke);
                    }
                },
            )
            .absolute()
            .left(px(caret_x))
            // Overlap the popover's hairline so the caret reads as part of it.
            .bottom(px(-CARET_HEIGHT + 1.))
            .w(px(CARET_WIDTH))
            .h(px(CARET_HEIGHT))
        };

        // The design's `0 16 40` drop in the theme's shadow colour, no ring.
        let drop_shadow = BoxShadow {
            color: t.shadow,
            offset: point(px(0.), px(16.)),
            blur_radius: px(40.),
            spread_radius: px(0.),
            inset: false,
        };
        let popover = v_flex()
            .id("agents-popover")
            .w_full()
            .p(px(PAD))
            .gap(px(2.))
            .overflow_hidden()
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(fill)
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![drop_shadow])
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .children(lines);
        // The caret hangs below the popover, outside its clip.
        let popover = div()
            .absolute()
            .left(px(left))
            .w(px(width))
            .child(popover)
            .child(caret);

        let popover = if self.closing {
            let exit = motion::duration(EXIT, cx).max(Duration::from_millis(1));
            popover
                .with_animation("agents-popover-out", Animation::new(exit), move |popover, t| {
                    let progress = ease_out_cubic(t);
                    popover.opacity(1. - progress).bottom(px(bottom - 8. * progress))
                })
                .into_any_element()
        } else {
            let fade_in = motion::duration(FADE_IN, cx).max(Duration::from_millis(1));
            popover
                .with_animation("agents-popover-in", Animation::new(fade_in), |popover, t| {
                    popover.opacity(ease_out_cubic(t))
                })
                .with_spring(
                    "agents-popover-rise",
                    SpringAnimation::new(motion::spring_pop())
                        .to(px(bottom))
                        .from(px(bottom - RISE)),
                    |popover, y| popover.map_element(|popover| popover.bottom(y)),
                )
                .into_any_element()
        };

        let root = div()
            .id("dove-agents-popover")
            .absolute()
            .inset_0()
            .key_context("DoveAgentsPopover")
            .track_focus(&self.focus_handle)
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_key_down(cx.listener(Self::on_key))
            .child(popover);
        if self.closing {
            root
        } else {
            let dismiss = |this: &mut Self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                this.dismiss(window, cx)
            };
            root.occlude()
                .on_mouse_down(MouseButton::Left, cx.listener(dismiss))
                .on_mouse_down(MouseButton::Right, cx.listener(dismiss))
        }
    }
}

/// Longest task line a worker's title quotes; the row truncates it anyway.
const TASK_MAX: usize = 80;

/// A row key for part of `session` (a worker by id, its finished line).
fn keyed(session: EntityId, part: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    session.as_u64().hash(&mut hasher);
    part.hash(&mut hasher);
    hasher.finish()
}

/// A session's row. While its workers run it says it orchestrates them,
/// unless it waits on you.
fn lead_row(entity: &Entity<AgentSession>, running: usize, now: Instant, t: &Tokens, cx: &App) -> RowData {
    let session = entity.read(cx);
    // "Flock · queue": the agent, then the session's own title.
    let title = if session.has_title() {
        SharedString::from(format!("{} · {}", session.info().name, session.title()))
    } else {
        session.title()
    };
    let needs_you = session.needs_you();
    let line = match workers::orchestrating(running) {
        Some(line) if !needs_you => SharedString::from(line),
        _ => activity_line(session),
    };
    RowData {
        key: entity.entity_id().as_u64(),
        action: RowAction::Session(entity.clone()),
        session: entity.clone(),
        logo: agent_logo(session.info(), px(LOGO), t),
        status_color: session_color(session, t),
        title,
        tag: None,
        label: activity_label(session),
        line,
        cost: session.usage().cost_usd.map(format_cost),
        // An idle session's time stands at its last activity.
        elapsed: Some(format_elapsed(
            if session.is_working() { now } else { session.last_activity() }.saturating_duration_since(session.started_at()),
        )),
        context: session.usage().context_used,
        needs_you,
        resume: session.interruption().is_some(),
        indent: 0.,
        done: false,
    }
}

/// A worker's row: its logo (a Flock worker's is Flock's, like its lead's),
/// its name and task, its agent (or model role) as the chip, its own cost,
/// time and context.
fn worker_row(entity: &Entity<AgentSession>, row: WorkerRow, now: Instant, t: &Tokens, cx: &App) -> RowData {
    let session = entity.read(cx);
    let worker = &session.subagents()[row.ix];
    let elapsed = session
        .subagent_span(&worker.id)
        .map(|(start, end)| format_elapsed(end.unwrap_or(now).saturating_duration_since(start)));
    RowData {
        key: keyed(entity.entity_id(), &worker.id),
        action: RowAction::Worker(entity.clone(), Arc::from(worker.name.as_str())),
        session: entity.clone(),
        logo: worker_logo(session.info(), worker, px(LOGO), t),
        status_color: row.chip.color(t),
        title: worker_title(worker),
        tag: worker
            .agent
            .as_deref()
            .or(worker.role.as_deref())
            .map(|tag| SharedString::from(tag.to_string())),
        label: row.chip.label(),
        line: row.line.into(),
        cost: worker.usage.cost_usd.map(format_cost),
        elapsed,
        context: worker.usage.context_used,
        needs_you: row.chip == WorkerChip::Review,
        resume: false,
        indent: row.depth.saturating_sub(1) as f32 * INDENT,
        done: row.phase == Phase::Done,
    }
}

/// "Csv · parse the rows": the worker's name, then its task's first line.
fn worker_title(worker: &Subagent) -> SharedString {
    let task = worker.task.lines().map(str::trim).find(|line| !line.is_empty());
    match task {
        Some(task) => {
            let task = task.char_indices().nth(TASK_MAX).map_or(task, |(end, _)| &task[..end]);
            format!("{} · {task}", worker.name).into()
        }
        None => worker.name.clone().into(),
    }
}
