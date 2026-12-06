//! The dock's agent stack: up to three agent logos in the store's session
//! order (needs-you first, then most recent activity), then a `+N` circle,
//! and an amber dot while any agent needs you. Clicking it asks the
//! workspace to open the agents popover anchored to it, naming the logo the
//! click landed on (a second click on it opens that agent's watch view).
//!
//! Motion follows design/NOTES.md "Agent activity ordering": every logo is
//! sprung to its slot, so when an agent becomes active it slides left into
//! slot 1 while the others shift right; a logo leaving the visible three
//! slides into the `+N` circle and fades while the count ticks; each activity
//! pulses a ring in the agent's status colour.
//!
//! The helpers at the bottom (logos, status colours and labels, formatting,
//! pills and buttons) are shared by the agents popover, the agents manager
//! and the agent settings page.

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::LazyLock,
    time::{Duration, Instant},
};

use dove_agents::{AgentInfo, Item, PlanStatus, Status, Subagent, ToolKind, ToolStatus, Usage};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentStore, AgentStoreEvent, status_color},
    motion,
    theme::{Tokens, tokens},
};

/// Logos shown before the rest collapse into the `+N` circle.
pub const MAX_LOGOS: usize = 3;
/// A logo, including its ring (the design's 24px `agent-*` circles).
const LOGO: f32 = 24.;
/// The ring around each logo, in the pill's colour.
const LOGO_RING: f32 = 2.;
/// Distance between neighbouring slots: the design's `gap: -7.2px`.
const STEP: f32 = LOGO - 7.2;
/// Same height and corner as the flight bar's block chips (the empty stack).
const CHIP_HEIGHT: f32 = 36.;
const CHIP_RADIUS: f32 = 11.;
const CHIP_PAD: f32 = 7.;
/// The pill around the logos (`dock-agents`): `padding: 4px 10px 4px 4px`,
/// 20px corners.
const PILL_PAD: f32 = 4.;
const PILL_RADIUS: f32 = 20.;
/// The needs-you dot after the stack, the gap before it and the extra
/// padding after it (the pill's right padding is 10, not 4, with the dot).
const NEEDS_DOT: f32 = 7.;
const NEEDS_GAP: f32 = 8.;
const NEEDS_TAIL: f32 = 6.;
/// The activity ring: how long it lasts and how far it spreads.
const PULSE: Duration = Duration::from_millis(650);
const PULSE_SPREAD: f32 = 6.;
/// How long a logo leaving the visible three is still drawn while it fades.
const LEAVE: Duration = Duration::from_millis(320);
/// The `+N` count roll.
const COUNT_TICK: Duration = Duration::from_millis(220);
const COUNT_SHIFT: f32 = 9.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AgentStackEvent {
    /// The stack was clicked; open the agents popover anchored to these
    /// bounds (window coordinates). `logo` is the session whose logo was
    /// under the click.
    Open { bounds: Bounds<Pixels>, logo: Option<EntityId> },
    /// The stack moved while pressed (its popover is open): re-anchor it.
    Moved(Bounds<Pixels>),
}

/// A logo in one of the visible slots, snapshotted so it can still be drawn
/// while it leaves (even if its session is gone).
struct Logo {
    id: EntityId,
    info: AgentInfo,
    status: Status,
}

struct Leaving {
    logo: Logo,
    slot: usize,
    since: Instant,
}

struct Pulse {
    generation: u64,
    at: Instant,
}

pub struct AgentStack {
    store: Entity<AgentStore>,
    /// The popover is open: drawn with the pressed tint.
    pressed: bool,
    hovered: bool,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The visible logos last frame, in slot order.
    shown: Vec<Logo>,
    leaving: Vec<Leaving>,
    /// Sessions past the visible three last frame.
    overflow: usize,
    /// The count the `+N` circle showed before its last tick.
    count_prev: usize,
    /// Bumped on every tick so the roll replays.
    count_generation: u64,
    count_changed_at: Option<Instant>,
    /// While the `+N` circle fades out: when it started and the count it showed.
    plus_hidden: Option<(Instant, usize)>,
    pulses: HashMap<EntityId, Pulse>,
    pulse_generation: u64,
    /// Each session is observed so status dots follow it.
    observed: HashMap<EntityId, Subscription>,
    prune_task: Option<Task<()>>,
    _store_subscription: Subscription,
}

impl EventEmitter<AgentStackEvent> for AgentStack {}

impl AgentStack {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let store = AgentStore::global(cx);
        let subscription = cx.subscribe(&store, |this, _, event: &AgentStoreEvent, cx| match event {
            AgentStoreEvent::Changed => {
                this.observe_sessions(cx);
                cx.notify();
            }
            AgentStoreEvent::Activity(id) => {
                this.pulse_generation += 1;
                this.pulses.insert(
                    *id,
                    Pulse {
                        generation: this.pulse_generation,
                        at: Instant::now(),
                    },
                );
                cx.notify();
            }
            AgentStoreEvent::ChatDeleted(_) => {}
        });
        let mut stack = Self {
            store,
            pressed: false,
            hovered: false,
            bounds: Rc::default(),
            shown: Vec::new(),
            leaving: Vec::new(),
            overflow: 0,
            count_prev: 0,
            count_generation: 0,
            count_changed_at: None,
            plus_hidden: None,
            pulses: HashMap::new(),
            pulse_generation: 0,
            observed: HashMap::new(),
            prune_task: None,
            _store_subscription: subscription,
        };
        stack.observe_sessions(cx);
        stack
    }

    /// Draw the stack pressed while its popover is open. While pressed, the
    /// stack reports [`AgentStackEvent::Moved`] when the bar relays it out.
    pub fn set_pressed(&mut self, pressed: bool, cx: &mut Context<Self>) {
        if self.pressed != pressed {
            self.pressed = pressed;
            cx.notify();
        }
    }

    /// Where the stack was laid out last frame, in window coordinates.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds.get()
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

    /// Redraw once the current leave animations are over, so their logos
    /// (and a fading `+N` circle) are dropped.
    fn schedule_prune(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.prune_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let _ = this.update(cx, |this, cx| {
                this.prune_task = None;
                cx.notify();
            });
        }));
    }

    fn render_plus(&self, visible: bool, tick: Duration, now: Instant, t: &Tokens) -> AnyElement {
        let count = if visible {
            self.overflow
        } else {
            self.plus_hidden.map_or(self.overflow, |(_, count)| count)
        };
        let rolling = self.count_generation > 0
            && !tick.is_zero()
            && self
                .count_changed_at
                .is_some_and(|at| now.duration_since(at) < tick);
        // Up when the count grows, down when it shrinks.
        let dir = if count >= self.count_prev { 1. } else { -1. };
        let label = |count: usize| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(plus_label(count))
        };
        let generation = self.count_generation;
        let current = if rolling {
            label(count)
                .with_animation(
                    ElementId::NamedInteger("agent-stack-count-in".into(), generation),
                    Animation::new(tick),
                    move |el, p| {
                        let eased = ease_out_cubic(p);
                        el.top(px(COUNT_SHIFT * dir * (1. - eased))).opacity(eased)
                    },
                )
                .into_any_element()
        } else {
            label(count).into_any_element()
        };
        let previous = rolling.then(|| {
            label(self.count_prev).with_animation(
                ElementId::NamedInteger("agent-stack-count-out".into(), generation),
                Animation::new(tick),
                move |el, p| {
                    let eased = ease_out_cubic(p);
                    el.top(px(-COUNT_SHIFT * dir * eased)).opacity(1. - eased)
                },
            )
        });

        div()
            .absolute()
            .top_0()
            .left(px(slot_x(MAX_LOGOS)))
            .size(px(LOGO))
            .rounded_full()
            .bg(t.raised_bg)
            .border_2()
            .border_color(t.agent_stack_ring)
            .overflow_hidden()
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_secondary)
            .child(current)
            .children(previous)
            .with_spring(
                "agent-stack-plus",
                SpringAnimation::new(motion::spring_move())
                    .to(if visible { 1f32 } else { 0f32 })
                    .from(0f32),
                |el, p| el.opacity(p.clamp(0., 1.)),
            )
            .into_any_element()
    }
}

impl Render for AgentStack {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let now = Instant::now();
        let leave = motion::duration(LEAVE, cx);
        let pulse_length = motion::duration(PULSE, cx);
        let tick = motion::duration(COUNT_TICK, cx);

        // Snapshot the visible slots from the store's order.
        let (count, needs_you, left) = {
            let store = self.store.read(cx);
            let sessions = store.sessions();
            let count = sessions.len();
            let needs_you = sessions
                .iter()
                .any(|session| session.read(cx).needs_you());
            let visible = &sessions[..count.min(MAX_LOGOS)];
            let same_ids = visible.len() == self.shown.len()
                && visible
                    .iter()
                    .zip(&self.shown)
                    .all(|(session, logo)| session.entity_id() == logo.id);
            let mut left = Vec::new();
            if same_ids {
                for (session, logo) in visible.iter().zip(&mut self.shown) {
                    let status = session.read(cx).status();
                    if logo.status != *status {
                        logo.status = status.clone();
                    }
                }
            } else {
                let next: Vec<Logo> = visible
                    .iter()
                    .map(|session| {
                        let session_ref = session.read(cx);
                        Logo {
                            id: session.entity_id(),
                            info: session_ref.info().clone(),
                            status: session_ref.status().clone(),
                        }
                    })
                    .collect();
                for (slot, logo) in std::mem::take(&mut self.shown).into_iter().enumerate() {
                    if !next.iter().any(|candidate| candidate.id == logo.id) {
                        left.push(Leaving { logo, slot, since: now });
                    }
                }
                self.shown = next;
            }
            (count, needs_you, left)
        };

        let mut prune_after = None;
        if !left.is_empty() && !leave.is_zero() {
            self.leaving.extend(left);
            prune_after = Some(leave);
        }
        let shown = &self.shown;
        self.leaving.retain(|leaving| {
            now.duration_since(leaving.since) < leave && !shown.iter().any(|logo| logo.id == leaving.logo.id)
        });
        self.pulses
            .retain(|id, pulse| now.duration_since(pulse.at) < pulse_length && shown.iter().any(|logo| logo.id == *id));

        let overflow = count.saturating_sub(MAX_LOGOS);
        if overflow != self.overflow {
            if overflow > 0 && self.overflow > 0 {
                self.count_prev = self.overflow;
                self.count_generation += 1;
                self.count_changed_at = Some(now);
            }
            if overflow == 0 {
                self.plus_hidden = Some((now, self.overflow));
                if !leave.is_zero() {
                    prune_after = Some(leave);
                }
            } else {
                self.plus_hidden = None;
            }
            self.overflow = overflow;
        }
        if self
            .plus_hidden
            .is_some_and(|(at, _)| now.duration_since(at) >= leave)
        {
            self.plus_hidden = None;
        }
        if let Some(after) = prune_after {
            self.schedule_prune(after, cx);
        }

        let plus_visible = overflow > 0;
        let plus_x = slot_x(MAX_LOGOS);
        let slots = self.shown.len() + usize::from(plus_visible);
        let width = if slots == 0 {
            0.
        } else {
            (slots - 1) as f32 * STEP + LOGO
        };

        // Back to front: leaving logos under everything, then the `+N`
        // circle, then the visible slots from last to first so slot 1 is on top.
        let mut layers: Vec<AnyElement> = Vec::with_capacity(self.leaving.len() + self.shown.len() + 1);
        for leaving in &self.leaving {
            let x = if plus_visible { plus_x } else { slot_x(leaving.slot) };
            layers.push(stack_logo(&leaving.logo, x, x, false, None, &t));
        }
        if plus_visible || self.plus_hidden.is_some() {
            layers.push(self.render_plus(plus_visible, tick, now, &t));
        }
        for (slot, logo) in self.shown.iter().enumerate().rev() {
            let x = slot_x(slot);
            // A logo entering while others overflow comes out of the `+N`
            // circle; otherwise it fades in where it lands.
            let from = if plus_visible { plus_x } else { x };
            let pulse = (!pulse_length.is_zero())
                .then(|| self.pulses.get(&logo.id).map(|pulse| (pulse.generation, pulse_length)))
                .flatten();
            layers.push(stack_logo(logo, x, from, true, pulse, &t));
        }

        let stack = div()
            .relative()
            .flex_none()
            .h(px(LOGO))
            .children(layers)
            .with_spring(
                "agent-stack-width",
                SpringAnimation::new(motion::spring_move()).to(px(width)),
                |stack, width| stack.w(width),
            );

        // The amber dot, plus the extra right padding the pill has with it.
        let needs_dot = div()
            .flex_none()
            .h(px(NEEDS_DOT))
            .overflow_hidden()
            .child(
                div()
                    .ml(px(NEEDS_GAP))
                    .size(px(NEEDS_DOT))
                    .rounded_full()
                    .bg(t.warning),
            )
            .with_spring(
                "agent-stack-needs-you",
                SpringAnimation::new(motion::spring_move()).to(if needs_you { 1f32 } else { 0f32 }),
                |dot, p| {
                    let p = p.clamp(0., 1.);
                    dot.w(px((NEEDS_GAP + NEEDS_DOT + NEEDS_TAIL) * p)).opacity(p)
                },
            );

        let probe = {
            let slot = self.bounds.clone();
            let pressed = self.pressed;
            let this = cx.entity().downgrade();
            canvas(
                move |bounds, window, cx| {
                    if slot.get() != Some(bounds) {
                        slot.set(Some(bounds));
                        window.request_animation_frame();
                        if pressed {
                            let _ = this.update(cx, |_, cx| cx.emit(AgentStackEvent::Moved(bounds)));
                        }
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };

        let chip = h_flex()
            .id("dove-agent-stack")
            .relative()
            .flex_none()
            .cursor_pointer()
            .child(probe)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.hovered != *hovered {
                    this.hovered = *hovered;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if let Some(bounds) = this.bounds.get() {
                    let logo = this.logo_at(bounds, event.position());
                    cx.emit(AgentStackEvent::Open { bounds, logo });
                }
            }));

        if count == 0 {
            // No agents: a block chip with the agent glyph.
            let chip = chip
                .h(px(CHIP_HEIGHT))
                .px(px(CHIP_PAD - 1.))
                .rounded(px(CHIP_RADIUS))
                // A transparent stroke keeps the size fixed when the pressed stroke shows.
                .border_1()
                .border_color(if self.pressed { t.accent_border } else { transparent_black() })
                .child(Icon::new(IconName::Bot).size(px(17.)).text_color(t.text_secondary));
            if self.pressed {
                return chip.bg(t.accent_tint).into_any_element();
            }
            let hover_bg = t.hover_bg;
            return chip
                .with_spring(
                    "agent-stack-hover",
                    SpringAnimation::new(motion::spring_move()).to(if self.hovered { 1f32 } else { 0f32 }),
                    move |chip, amount| chip.bg(hover_bg.opacity(amount.clamp(0., 1.))),
                )
                .into_any_element();
        }

        // The design's `dock-agents` pill, the same open or closed.
        let rest = t.agent_stack_bg;
        let lit = t.hover_bg;
        chip.p(px(PILL_PAD))
            .rounded(px(PILL_RADIUS))
            .shadow(vec![t.agent_stack_shadow.clone()])
            .child(stack)
            .child(needs_dot)
            .with_spring(
                "agent-stack-pill-hover",
                SpringAnimation::new(motion::spring_move()).to(self.hovered),
                move |chip, phase| chip.bg(phase.interpolate_clamped(rest, lit)),
            )
            .into_any_element()
    }
}

impl AgentStack {
    /// The session whose logo is under `position` (window coordinates),
    /// the stack laid out in `bounds`. Slot 1 is drawn on top.
    fn logo_at(&self, bounds: Bounds<Pixels>, position: Point<Pixels>) -> Option<EntityId> {
        let x = f32::from(position.x - bounds.left()) - PILL_PAD;
        self.shown
            .iter()
            .enumerate()
            .find(|(slot, _)| (slot_x(*slot)..slot_x(*slot) + LOGO).contains(&x))
            .map(|(_, logo)| logo.id)
    }
}

fn slot_x(slot: usize) -> f32 {
    slot as f32 * STEP
}

/// One logo of the stack, ringed in the pill's colour, sprung to `x` (from
/// `from_x` when it first appears) and faded to `shown`.
fn stack_logo(
    logo: &Logo,
    x: f32,
    from_x: f32,
    shown: bool,
    pulse: Option<(u64, Duration)>,
    t: &Tokens,
) -> AnyElement {
    let color = status_color(&logo.status, t);
    let ring = pulse.map(|(generation, length)| {
        div()
            .absolute()
            .rounded_full()
            .border_2()
            .border_color(color)
            .with_animation(
                ElementId::NamedInteger("agent-stack-pulse".into(), generation),
                Animation::new(length),
                move |ring, p| {
                    let spread = PULSE_SPREAD * ease_out_cubic(p);
                    ring.top(px(-spread))
                        .left(px(-spread))
                        .size(px(LOGO + 2. * spread))
                        .border_color(color.opacity(1. - p))
                },
            )
    });
    div()
        .absolute()
        .top_0()
        .size(px(LOGO))
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(t.agent_stack_ring)
                .child(agent_logo(&logo.info, px(LOGO - 2. * LOGO_RING), t)),
        )
        .children(ring)
        .with_spring(
            ("agent-stack-x", logo.id),
            SpringAnimation::new(motion::spring_move()).to(px(x)).from(px(from_x)),
            |el, x| el.left(x),
        )
        .with_spring(
            ("agent-stack-shown", logo.id),
            SpringAnimation::new(motion::spring_move())
                .to(if shown { 1f32 } else { 0f32 })
                .from(0f32),
            |el, p| el.map_element(|el| el.opacity(p.clamp(0., 1.))),
        )
        .into_any_element()
}

/// `+N` without allocating per frame.
fn plus_label(count: usize) -> SharedString {
    static LABELS: LazyLock<Vec<SharedString>> =
        LazyLock::new(|| (0..100).map(|n| SharedString::from(format!("+{n}"))).collect());
    LABELS
        .get(count)
        .cloned()
        .unwrap_or_else(|| SharedString::new_static("+99"))
}

// Shared by the agents popover, the agents manager and agent settings.

/// At this size and below Flock's logo uses the optical-size cut of its
/// mark: larger doves, closer together.
const FLOCK_SMALL: f32 = 18.;

/// What an agent's round logo shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentMark {
    /// Flock's three doves, cream on clay: its lead and every one of its
    /// workers (they tell apart by name and status dot).
    Flock,
    /// Another agent's initials on the accent tint ("Claude Code" → "CC").
    Initials(SharedString),
}

impl AgentMark {
    /// The mark of a session running `info`'s agent.
    pub fn of(info: &AgentInfo) -> Self {
        if is_flock(info) { Self::Flock } else { Self::Initials(initials(&info.name)) }
    }

    /// The mark of `worker`, a subagent of a session running `lead`'s agent:
    /// a Flock worker's (it runs an agent definition) is Flock's, another
    /// agent's subagent shows its agent's.
    pub fn of_worker(lead: &AgentInfo, worker: &Subagent) -> Self {
        if worker.agent.is_some() { Self::Flock } else { Self::of(lead) }
    }
}

/// Whether `info` is Flock, dove's own agent.
pub fn is_flock(info: &AgentInfo) -> bool {
    &*info.name == dove_agents::native::NAME
}

/// An agent's logo as a round tile of `size`: Flock's mark, or another
/// agent's initials on the accent tint.
pub fn agent_logo(info: &AgentInfo, size: Pixels, t: &Tokens) -> AnyElement {
    mark_logo(AgentMark::of(info), size, t)
}

/// A subagent's logo (see [`AgentMark::of_worker`]).
pub fn worker_logo(lead: &AgentInfo, worker: &Subagent, size: Pixels, t: &Tokens) -> AnyElement {
    mark_logo(AgentMark::of_worker(lead, worker), size, t)
}

fn mark_logo(mark: AgentMark, size: Pixels, t: &Tokens) -> AnyElement {
    match mark {
        AgentMark::Flock => flock_logo(size, t),
        AgentMark::Initials(initials) => div()
            .flex_none()
            .size(size)
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .overflow_hidden()
            .bg(t.accent_tint)
            .text_color(t.accent)
            .text_size(size * 0.4)
            .font_weight(FontWeight::SEMIBOLD)
            .child(initials)
            .into_any_element(),
    }
}

/// Flock's logo as a disc of `size`: three cream doves in a V on clay.
pub fn flock_logo(size: Pixels, t: &Tokens) -> AnyElement {
    flock_base(size, t).rounded_full().into_any_element()
}

/// Flock's logo as a rounded square of `size` with corners of `radius`:
/// its chat block's icon and the palette's Flock rows.
pub fn flock_tile(size: Pixels, radius: Pixels, t: &Tokens) -> Div {
    flock_base(size, t).rounded(radius)
}

fn flock_base(size: Pixels, t: &Tokens) -> Div {
    let mark = if size <= px(FLOCK_SMALL) { "brand/flock-mark-small.svg" } else { "brand/flock-mark.svg" };
    div()
        .flex_none()
        .size(size)
        .overflow_hidden()
        .bg(t.flock_tile)
        .child(svg().path(mark).size(size).text_color(t.flock_mark))
}

/// "Flock" → "F", "Code Review" → "CR".
fn initials(name: &str) -> SharedString {
    let initials: String = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    initials.into()
}

/// A session's status colour: amber whenever it waits on you (an approval
/// can be pending while the backend still reports `Working`).
pub fn session_color(session: &AgentSession, t: &Tokens) -> Hsla {
    if session.needs_you() {
        t.warning
    } else {
        status_color(session.status(), t)
    }
}

/// The status pill's word: what a working agent is doing right now
/// (editing, running, reading...), else its status, lower case as the
/// design draws pills.
pub fn activity_label(session: &AgentSession) -> &'static str {
    if session.needs_you() {
        return "needs you";
    }
    match session.status() {
        Status::Starting => "starting",
        Status::Idle => "idle",
        Status::NeedsYou => "needs you",
        Status::Done => "done",
        Status::Interrupted => "interrupted",
        Status::Failed(_) => "failed",
        Status::Exited => "exited",
        Status::Working => {
            // The live tool is near the end of the transcript.
            let items = session.items();
            let running = items.iter().rev().take(16).find_map(|item| match item {
                Item::Tool(call) if matches!(call.status, ToolStatus::Pending | ToolStatus::Running) => {
                    Some(call.kind)
                }
                _ => None,
            });
            match running {
                Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => "editing",
                Some(ToolKind::Execute) => "running",
                Some(ToolKind::Read | ToolKind::Search | ToolKind::Fetch) => "reading",
                Some(ToolKind::Task) => "delegating",
                Some(ToolKind::Think) => "thinking",
                Some(ToolKind::Other) => "working",
                None => match items.last() {
                    Some(Item::Thinking { .. }) => "thinking",
                    Some(Item::Assistant { .. }) => "writing",
                    _ => "working",
                },
            }
        }
    }
}

/// One line on what the session last did: the open question, the failure,
/// the running tool or the latest text.
pub fn activity_line(session: &AgentSession) -> SharedString {
    if let Some(approval) = session.approval() {
        return clip_line(&approval.title);
    }
    if let Status::Failed(reason) = session.status() {
        return clip_line(reason);
    }
    // What happened, and that it waits for Resume: not its last words.
    if let Some(cut) = session.interruption() {
        return cut.line().into();
    }
    match session.items().last() {
        Some(Item::Tool(call)) => clip_line(&call.title),
        Some(Item::User { text, .. }) if crate::panes::agent::turns::is_injected(text) => {
            SharedString::new_static("reading messages…")
        }
        Some(Item::Assistant { text, .. } | Item::User { text, .. } | Item::Notice { text, .. }) => {
            clip_line(text)
        }
        Some(Item::Thinking { .. }) => SharedString::new_static("thinking…"),
        Some(Item::Image { path, caption, .. }) => match caption {
            Some(caption) => clip_line(caption),
            None => clip_line(&path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()),
        },
        Some(Item::Plan { entries, .. }) => {
            let done = entries.iter().filter(|entry| entry.status == PlanStatus::Done).count();
            format!("plan · {done}/{} done", entries.len()).into()
        }
        None => SharedString::new_static(match session.status() {
            Status::Starting => "starting…",
            Status::Idle => "ready for a prompt",
            Status::Exited => "exited",
            _ => "",
        }),
    }
}

/// The last non-empty line of `text`, at most 120 characters.
fn clip_line(text: &str) -> SharedString {
    let line = text
        .trim_end()
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .trim();
    let line = line
        .char_indices()
        .nth(120)
        .map_or(line, |(end, _)| &line[..end]);
    SharedString::from(line.to_string())
}

/// Tokens in and out of a session.
pub fn total_tokens(usage: &Usage) -> u64 {
    usage.input_tokens + usage.output_tokens
}

/// `$1.84`. Amounts that round to zero print `$0.00`, never `$-0.00`.
pub fn format_cost(usd: f64) -> SharedString {
    let cents = (usd * 100.).round();
    // `-0.0 == 0.0`, so this also clears the sign of a negative zero.
    let usd = if cents == 0. { 0. } else { cents / 100. };
    format!("${usd:.2}").into()
}

/// `58s`, `4m12s`, `1h05m`.
pub fn format_elapsed(elapsed: Duration) -> SharedString {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s").into()
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60).into()
    } else {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60).into()
    }
}

/// `860`, `86k`, `1.1M`.
pub fn format_tokens(tokens: u64) -> SharedString {
    if tokens < 1000 {
        tokens.to_string().into()
    } else if tokens < 1_000_000 {
        format!("{}k", tokens / 1000).into()
    } else {
        format!("{:.1}M", tokens as f64 / 1_000_000.).into()
    }
}

/// A status pill: a dot and a word in `color` on its tint (the design's
/// `padding: 1px 8px`, 11px type).
pub fn status_pill(label: &'static str, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(
            div()
                .text_size(t.chip_size)
                .whitespace_nowrap()
                .text_color(color)
                .child(label),
        )
}

/// The button an interrupted session shows instead of its status pill:
/// "Resume", which goes on with the session and every agent under it.
/// Amber and filled, like Review: the session waits on the user.
pub fn resume_pill(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    let hover = t.warning.opacity(0.88);
    h_flex()
        .id(id)
        .relative()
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
        .child("Resume")
}

/// A 4px bar of how much of the context window is used, eased to its value.
/// Amber past 80%.
pub fn context_bar(id: impl Into<ElementId>, fraction: Option<f32>, width: f32, t: &Tokens) -> AnyElement {
    let fraction = fraction.unwrap_or(0.).clamp(0., 1.);
    let fill = if fraction > 0.8 { t.warning } else { t.text_secondary };
    div()
        .flex_none()
        .w(px(width))
        .h(px(4.))
        .rounded(px(2.))
        .bg(t.border)
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(fill)
                .with_spring(
                    id,
                    SpringAnimation::new(motion::spring_move()).to(px(width * fraction)),
                    |bar, width| bar.w(width),
                ),
        )
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// Filled amber: the answer that unblocks an agent.
    Warning,
    /// Outlined, on the panel.
    Plain,
}

/// A small button. Pass `enabled = false` to draw it dimmed; the caller
/// then attaches no handler.
pub fn agent_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    kind: ButtonKind,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (bg, fg, border) = match kind {
        ButtonKind::Warning => (t.warning, t.on_primary, t.warning),
        ButtonKind::Plain => (t.panel_bg, t.text, t.border_strong),
    };
    let hover = match kind {
        ButtonKind::Warning => bg.opacity(0.88),
        ButtonKind::Plain => t.hover_bg,
    };
    h_flex()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(7.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(t.row_size)
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .text_color(fg)
        .when_some(icon, |button, icon| button.child(Icon::new(icon).size(px(13.)).text_color(fg)))
        .child(Into::<SharedString>::into(label))
        .map(|button| {
            if enabled {
                button.cursor_pointer().hover(move |style| style.bg(hover))
            } else {
                button.opacity(0.45)
            }
        })
}

pub(crate) fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1. - t.clamp(0., 1.);
    1. - inv * inv * inv
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    /// `SharedString` as an owned `String`, so comparisons need no `AsRef`
    /// inference.
    fn text(value: SharedString) -> String {
        value.to_string()
    }

    #[test]
    fn formats_elapsed_like_the_design() {
        assert_eq!(text(format_elapsed(Duration::from_secs(58))), "58s");
        assert_eq!(text(format_elapsed(Duration::from_secs(252))), "4m12s");
        assert_eq!(text(format_elapsed(Duration::from_secs(3900))), "1h05m");
    }

    #[test]
    fn formats_tokens_and_cost() {
        assert_eq!(text(format_tokens(860)), "860");
        assert_eq!(text(format_tokens(86_400)), "86k");
        assert_eq!(text(format_tokens(1_120_000)), "1.1M");
        assert_eq!(text(format_cost(2.314)), "$2.31");
        assert_eq!(text(format_cost(-0.0)), "$0.00");
        assert_eq!(text(format_cost(-0.001)), "$0.00");
    }

    #[test]
    fn initials_take_two_words() {
        assert_eq!(text(initials("Code Review")), "CR");
        assert_eq!(text(initials("Flock")), "F");
        assert_eq!(text(initials("qwen-code")), "QC");
    }

    fn info(name: &str) -> AgentInfo {
        AgentInfo {
            name: name.into(),
            description: "".into(),
            version: None,
            install: dove_agents::InstallState::Installed,
            signed_in: None,
        }
    }

    fn subagent(name: &str, agent: Option<&str>) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.into(),
            task: String::new(),
            status: Status::Working,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: agent.map(Into::into),
            node: None,
        }
    }

    #[test]
    fn flock_leads_and_workers_show_flocks_mark() {
        let flock = info(dove_agents::native::NAME);
        assert_eq!(AgentMark::of(&flock), AgentMark::Flock);
        // Every worker, whatever its agent definition, even without one.
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Routes", Some("worker"))), AgentMark::Flock);
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Review1", Some("reviewer"))), AgentMark::Flock);
        assert_eq!(AgentMark::of_worker(&flock, &subagent("Helper", None)), AgentMark::Flock);
        // Other agents keep their initials, their subagents too.
        let claude = info("Claude Code");
        assert_eq!(AgentMark::of(&claude), AgentMark::Initials("CC".into()));
        assert_eq!(AgentMark::of_worker(&claude, &subagent("explore", None)), AgentMark::Initials("CC".into()));
        assert_eq!(AgentMark::of(&info("Flockish")), AgentMark::Initials("F".into()));
    }

    #[test]
    fn clips_to_the_last_line() {
        assert_eq!(text(clip_line("first\nsecond\n\n")), "second");
        assert_eq!(text(clip_line(&"x".repeat(200))).len(), 120);
    }

    #[test]
    fn plus_labels_cap_at_99() {
        assert_eq!(text(plus_label(2)), "+2");
        assert_eq!(text(plus_label(250)), "+99");
    }
}
