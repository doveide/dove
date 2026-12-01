//! The desktop dock's window: the docked bar (frame 18773), the panel it
//! expands into on hover (18863), the vertical bar on a side edge with its
//! hover cards (19841), the toasts, and dragging it to a snap point with
//! the guides of frame 19034.
//!
//! The window is transparent and larger than what it draws (it leaves its
//! cards room to open toward the middle of the screen, and their shadows
//! room); a window region limits the mouse to the cards, so clicks anywhere
//! else reach the windows below. Every card records its bounds while it
//! lays out; the last element of the frame hands them to
//! [`platform::set_region`]. Window-system calls run in a task after the
//! frame (see [`platform`]), never inside an update.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{ApprovalKind, Attachment, Item, MessageKind, PlanStatus, Status, TaskState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    DesktopDock, Restore,
    model::{self, AgentKey, AgentSnap, AgentState, ApprovalSnap, DockEvent, DockModel, EditStamp, Tone},
    overlay::{OverlayState, SnapOverlay},
    platform::{self, Native, Shape},
    ring::{self, Sweep},
    settings::{DockSettings, DoubleClick},
    snap::{self, Align, Monitor, Orientation, Placement, Rect, Reach, Side, Target},
};
use crate::{
    agents::{AgentSession, AgentStore},
    chrome::{
        agent_stack::{activity_line, agent_logo, format_cost, format_elapsed},
        workers,
    },
    motion,
    panes::{PaneDeps, agent::flock::plain_line},
    settings::Material,
    theme::{self, Tokens, tokens},
};
use crate::panes::agent::composer::{Composer, ComposerDeps, ComposerEvent, SteerBox};

// The frames' sizes, in logical pixels before the size setting's factor.
const PANEL_W: f32 = 400.;
const TOAST_W: f32 = 340.;
const SIDE_CARD_W: f32 = 262.;
/// Between the bar and the cards over or under it.
const CARD_GAP: f32 = 14.;
/// Between a vertical bar and the cards beside it.
const SIDE_GAP: f32 = 20.;
/// The tallest stack the cards over a horizontal bar reach.
const REACH_H: f32 = 560.;
/// The horizontal bar's size before it is first measured.
const BAR_GUESS: (f32, f32) = (348., 52.);
const AVATAR: f32 = 34.;
const LOGO: f32 = 26.;
const ROW_H: f32 = 52.;
/// Rows of the panel's list before it scrolls.
const MAX_ROWS: usize = 5;
const MAX_TOASTS: usize = 3;
const TOAST_LIFE: Duration = Duration::from_secs(6);
/// After the last agent finishes, "While agents run" keeps the dock up
/// this long, so the toast that says so can be read.
pub const LINGER: Duration = Duration::from_secs(8);
/// A press that moves this far (logical pixels) drags the dock.
const DRAG_SLOP: f32 = 4.;
const EXPAND_DELAY: Duration = Duration::from_millis(140);
const COLLAPSE_DELAY: Duration = Duration::from_millis(320);
const FADE: Duration = Duration::from_millis(180);
const SETTLE: Duration = Duration::from_millis(220);
/// After the dock starts, what agents report is the state they were
/// restored in, not news.
const QUIET_START: Duration = Duration::from_secs(5);
/// Room around the window's content for the cards' soft shadows.
const SHADOW_ROOM: f32 = 48.;
/// Drop shadows `(y, blur)`: the bar's, the toasts' and cards', the panel's.
/// Softer than the frames' (`0 12 30`, `0 16 40`): the window region,
/// which also takes the clicks, ends where they fade out.
const BAR_SHADOW: (f32, f32) = (6., 14.);
const CARD_SHADOW: (f32, f32) = (6., 14.);
const PANEL_SHADOW: (f32, f32) = (8., 18.);

/// Something fading in or out.
#[derive(Clone, Copy, Debug)]
struct Presence {
    on: bool,
    since: Instant,
}

impl Presence {
    fn hidden() -> Self {
        Self {
            on: false,
            since: ago(Duration::from_secs(10)),
        }
    }

    /// 0 (gone) to 1 (fully there), eased.
    fn level(&self, duration: Duration) -> f32 {
        let t = if duration.is_zero() {
            1.
        } else {
            (self.since.elapsed().as_secs_f32() / duration.as_secs_f32()).min(1.)
        };
        let eased = ease_out(t);
        if self.on { eased } else { 1. - eased }
    }

    fn settled(&self, duration: Duration) -> bool {
        self.since.elapsed() >= duration
    }

    /// Turn on or off, continuing from where a running fade is.
    fn set(&mut self, on: bool, duration: Duration) {
        if self.on == on {
            return;
        }
        let level = self.level(duration);
        let remaining = if on { 1. - level } else { level };
        let done = duration.mul_f32((1. - remaining).clamp(0., 1.));
        self.on = on;
        self.since = ago(done);
    }
}

/// The instant `elapsed` ago (now, this early after boot).
fn ago(elapsed: Duration) -> Instant {
    let now = Instant::now();
    now.checked_sub(elapsed).unwrap_or(now)
}

fn ease_out(t: f32) -> f32 {
    let inv = 1. - t.clamp(0., 1.);
    1. - inv * inv * inv
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastKind {
    Done,
    Failed,
    Edit,
}

#[derive(Clone, Debug)]
struct Toast {
    id: u64,
    kind: ToastKind,
    key: AgentKey,
    title: SharedString,
    detail: SharedString,
    born: Instant,
}

/// A press on the bar that may turn into a drag.
#[derive(Clone, Copy, Debug)]
struct Press {
    cursor: (f32, f32),
    bar: Rect,
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    /// From the bar's corner to the pointer, physical pixels.
    grab: (f32, f32),
    /// Where the bar is now.
    rect: Rect,
    target: Option<Target>,
}

/// The bar gliding to where it was dropped.
#[derive(Clone, Copy, Debug)]
struct Settle {
    from: Rect,
    to: Rect,
    since: Instant,
    duration: Duration,
}

/// Where everything is this frame, in physical pixels.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    window: Rect,
    bar: Rect,
    orientation: Orientation,
    side: Side,
    align: Align,
    /// Only the bar (dragging or gliding).
    bare: bool,
}

/// Shapes recorded while laying out, for the window region.
#[derive(Default)]
struct RegionState {
    shapes: Vec<Shape>,
    applied: Option<(Vec<Shape>, f32)>,
}

pub struct DockView {
    store: Entity<AgentStore>,
    settings: DockSettings,
    material: Material,
    native: Option<Native>,
    visible: bool,
    shown: Presence,

    model: DockModel,
    /// Every agent, unfiltered, for the toasts' events.
    all: Vec<AgentSnap>,
    sessions: HashMap<u64, Entity<AgentSession>>,
    /// Plan progress by session, with the transcript length it was read at.
    plans: HashMap<u64, (usize, Option<f32>)>,
    /// When each question was first seen, for the toast's age.
    approvals_seen: HashMap<Arc<str>, Instant>,
    toasts: Vec<Toast>,
    next_toast: u64,
    spin_since: Instant,
    fullscreen: bool,

    monitors: Vec<Monitor>,
    /// The bar's measured logical size: horizontal, vertical.
    measured: [Rc<Cell<Option<(f32, f32)>>>; 2],
    applied_window: Option<Rect>,
    region: Rc<RefCell<RegionState>>,

    expanded: Presence,
    hover_bar: bool,
    hover_panel: bool,
    hover_task: Option<Task<()>>,
    /// The vertical bar's hovered avatar and its card.
    side_card: Option<usize>,
    side_presence: Presence,
    hover_card: bool,
    side_task: Option<Task<()>>,
    /// The session "Steer …" talks to, when picked from the panel.
    selected: Option<u64>,
    /// The steer field: the chat's composer as a steer box, attachments
    /// as chips over one row that grows to a few lines.
    steer: Entity<Composer>,
    steer_target: Option<u64>,
    /// The steer field's placeholder, "Steer Flock…".
    steer_placeholder: SharedString,
    /// The steer field has the keys (its window active); it keeps the panel
    /// open, as does a draft in it ([`Self::steer_holds`]).
    steer_has_focus: bool,
    /// The steer field holds text or attachments.
    steer_holds: bool,

    press: Option<Press>,
    drag: Option<Drag>,
    settle: Option<Settle>,
    /// A drag just ended: the click it ends with is not a click.
    dragged: bool,
    overlay: Option<(AnyWindowHandle, Entity<SnapOverlay>, Option<Native>)>,
    overlay_monitor: Option<usize>,

    created: Instant,
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl DockView {
    pub fn new(settings: DockSettings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = AgentStore::global(cx);
        let look = SteerBox {
            lines: 3,
            scale: settings.size.factor(),
            framed: true,
            icon: Some((IconName::Sparkles, |t| t.accent)),
        };
        // No folder of its own: attachment chips name whole paths.
        let deps = ComposerDeps { cwd: PathBuf::new(), agent_name: "…".into() };
        let steer = cx.new(|cx| Composer::steer_box(deps, look, window, cx));
        let subscriptions = vec![
            cx.observe(&store, |this, _, cx| this.refresh(cx)),
            cx.observe(&steer, |this, steer, cx| {
                let holds = steer.read(cx).has_draft();
                if holds != this.steer_holds {
                    this.steer_holds = holds;
                    this.update_expand(cx);
                }
            }),
            cx.subscribe_in(&steer, window, |this, _, event: &ComposerEvent, window, cx| match event {
                ComposerEvent::Submit { text, attachments, .. } => this.send_steer(text.clone(), attachments.clone(), window, cx),
                ComposerEvent::Focused(true) => {
                    this.steer_has_focus = true;
                    this.update_expand(cx);
                }
                ComposerEvent::Focused(false) => {
                    this.steer_has_focus = false;
                    platform::set_click_activates(false);
                    this.update_expand(cx);
                }
                _ => {}
            }),
            cx.observe_global::<PaneDeps>(|_, cx| cx.notify()),
        ];
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    return;
                }
            }
        });
        let native = platform::native(window);
        if let Some(native) = native {
            platform::install_dock(native);
        }
        let mut this = Self {
            store,
            settings,
            material: theme::material(cx),
            native,
            visible: false,
            shown: Presence::hidden(),
            model: DockModel::default(),
            all: Vec::new(),
            sessions: HashMap::new(),
            plans: HashMap::new(),
            approvals_seen: HashMap::new(),
            toasts: Vec::new(),
            next_toast: 0,
            spin_since: Instant::now(),
            fullscreen: false,
            monitors: platform::monitors(),
            measured: [Rc::new(Cell::new(None)), Rc::new(Cell::new(None))],
            applied_window: None,
            region: Rc::new(RefCell::new(RegionState::default())),
            expanded: Presence::hidden(),
            hover_bar: false,
            hover_panel: false,
            hover_task: None,
            side_card: None,
            side_presence: Presence::hidden(),
            hover_card: false,
            side_task: None,
            selected: None,
            steer,
            steer_target: None,
            steer_placeholder: "Steer…".into(),
            steer_has_focus: false,
            steer_holds: false,
            press: None,
            drag: None,
            settle: None,
            dragged: false,
            overlay: None,
            overlay_monitor: None,
            created: Instant::now(),
            _tick: tick,
            _subscriptions: subscriptions,
        };
        // The first snapshot sets the baseline: what already happened is no news.
        this.refresh(cx);
        this.toasts.clear();
        this
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Whether toasts are still up (the dock lingers for them).
    pub fn has_toasts(&self) -> bool {
        !self.toasts.is_empty()
    }

    pub fn set_settings(&mut self, settings: DockSettings, cx: &mut Context<Self>) {
        let on_top_changed = settings.on_top != self.settings.on_top;
        self.settings = settings;
        if on_top_changed {
            self.apply_topmost(cx);
        }
        self.applied_window = None;
        self.refresh(cx);
    }

    /// Show the dock (without taking the focus) or hide it.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        let Some(native) = self.native else {
            return;
        };
        if visible {
            self.monitors = platform::monitors();
            self.shown = Presence {
                on: true,
                since: Instant::now(),
            };
            // Place it before it shows: a hidden window draws no frames.
            let geometry = self.geometry(self.monitor().map_or(1., |monitor| monitor.scale));
            self.applied_window = Some(geometry.window);
            self.region.borrow_mut().applied = None;
            let rect = geometry.window;
            let topmost = self.settings.on_top && !self.fullscreen;
            cx.spawn(async move |_, _| {
                platform::clear_backdrop(native);
                platform::set_rect(native, rect);
                platform::set_topmost(native, topmost);
                platform::show(native, true);
            })
            .detach();
        } else {
            self.expanded = Presence::hidden();
            self.side_card = None;
            self.press = None;
            self.drag = None;
            self.settle = None;
            self.toasts.clear();
            self.hide_overlay(cx);
            cx.spawn(async move |_, _| {
                platform::show(native, false);
                platform::clear_notification(native);
            })
            .detach();
        }
        cx.notify();
    }

    fn apply_topmost(&self, cx: &mut Context<Self>) {
        if let Some(native) = self.native {
            let topmost = self.settings.on_top && !self.fullscreen;
            cx.spawn(async move |_, _| platform::set_topmost(native, topmost)).detach();
        }
    }

    // Data.

    /// Rebuild the rows from the store, announce what changed, and redraw.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.rebuild(cx);
        cx.notify();
    }

    /// Rebuild the rows from the store and announce what changed.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let snaps = self.snapshot(cx);
        let events = model::events(&self.all, &snaps);
        self.all = snaps.clone();
        self.model = model::build(snaps, self.settings.agents);
        let now = Instant::now();
        let live: Vec<Arc<str>> = self
            .all
            .iter()
            .filter_map(|snap| snap.approval.as_ref().map(|approval| approval.id.clone()))
            .collect();
        self.approvals_seen.retain(|id, _| live.contains(id));
        for id in live {
            self.approvals_seen.entry(id).or_insert(now);
        }
        // Sessions and workers restored at launch report their old endings.
        if self.created.elapsed() >= QUIET_START {
            for event in events {
                self.announce(event, cx);
            }
        }
        let target = self.model.steer_target(self.selected);
        if target != self.steer_target {
            self.steer_target = target;
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let monitors = platform::monitors();
        let mut redraw = false;
        if monitors != self.monitors {
            self.monitors = monitors;
            self.applied_window = None;
            redraw = true;
        }
        let fullscreen = platform::fullscreen_app();
        if fullscreen != self.fullscreen {
            self.fullscreen = fullscreen;
            self.apply_topmost(cx);
        }
        let before = self.toasts.len();
        self.toasts.retain(|toast| toast.born.elapsed() < TOAST_LIFE + FADE);
        if self.toasts.len() != before {
            // Not from inside this view's update: the dock reads it.
            cx.defer(DesktopDock::sync);
            redraw = true;
        }
        // Elapsed times and worker lines move without store events. Redraw
        // only when the dock then reads differently (a dock of finished
        // agents draws nothing), or while something on it counts by itself:
        // a question's age, a toast's life.
        let shown = std::mem::take(&mut self.model);
        self.rebuild(cx);
        if redraw
            || !model::draws_same(&shown, &self.model)
            || !self.approvals_seen.is_empty()
            || !self.toasts.is_empty()
        {
            cx.notify();
        }
    }

    /// One snapshot of every agent: each session, then its workers.
    fn snapshot(&mut self, cx: &App) -> Vec<AgentSnap> {
        let store = self.store.read(cx);
        let mut snaps = Vec::new();
        self.sessions.clear();
        for entity in store.sessions() {
            let id = entity.entity_id().as_u64();
            self.sessions.insert(id, entity.clone());
            let session = entity.read(cx);
            let name: SharedString = session.info().name.to_string().into();
            let list = workers::workers(session.subagents(), session.messages(), false);
            let state = session_state(session);
            let progress = match state {
                AgentState::Done => Some(1.),
                _ => self.plan_progress(id, session).or_else(|| board_progress(session)),
            };
            let activity = match list.running {
                0 => SharedString::from(plain_line(&activity_line(session))),
                1 => "watching 1 worker".into(),
                n => format!("watching {n} workers").into(),
            };
            let detail = if list.running > 0 {
                let busy: Vec<String> = list
                    .rows
                    .iter()
                    .filter(|row| row.phase != workers::Phase::Done)
                    .map(|row| format!("{}: {}", session.subagents()[row.ix].name, row.line))
                    .collect();
                format!("Watching {} {}. {}", list.running, plural(list.running, "worker"), busy.join(", ")).into()
            } else {
                activity.clone()
            };
            let approval = session.approval().map(|approval| ApprovalSnap {
                id: approval.id.clone(),
                title: approval.title.clone().into(),
                detail: approval
                    .detail
                    .clone()
                    .or_else(|| {
                        let tool = approval.tool.as_ref()?;
                        let ix = session.item_index(tool)?;
                        match &session.items()[ix] {
                            Item::Tool(call) => Some(call.title.clone()),
                            _ => None,
                        }
                    })
                    .map(|detail| first_line(&detail).into()),
                options: approval.options.clone(),
            });
            let work = session.work();
            let (added, removed) = work.totals();
            let edits = EditStamp {
                count: work.current().map_or(0, |current| current.item + 1),
                added,
                removed,
                file: work.current().map(|current| relative_path(&current.path, session.cwd())),
            };
            snaps.push(AgentSnap {
                key: AgentKey { session: id, worker: None },
                name: name.clone(),
                label: if session.has_title() {
                    format!("{name} · {}", session.title()).into()
                } else {
                    name.clone()
                },
                activity,
                detail,
                state,
                progress,
                cost: session.usage().cost_usd,
                elapsed: session
                    .turn_started()
                    .map(|started| started.elapsed())
                    .or_else(|| state.is_running().then(|| session.started_at().elapsed())),
                approval,
                edits,
            });
            for row in &list.rows {
                let agent = &session.subagents()[row.ix];
                let worker_name: Arc<str> = agent.name.as_str().into();
                let state = match (&agent.status, row.chip) {
                    (_, workers::WorkerChip::Review) | (Status::NeedsYou, _) => AgentState::NeedsYou,
                    (status, _) => status_state(status),
                };
                let progress = match state {
                    AgentState::Done => Some(1.),
                    _ => session
                        .worker_session(&agent.name)
                        .and_then(|worker| plan_of(worker.read(cx).items())),
                };
                let edits_by = session
                    .worker_edits()
                    .iter()
                    .filter(|edit| *edit.agent == *agent.name)
                    .collect::<Vec<_>>();
                let edits = EditStamp {
                    count: edits_by.len(),
                    added: 0,
                    removed: 0,
                    file: edits_by.last().map(|edit| {
                        edit.call
                            .locations
                            .first()
                            .map(|path| relative_path(path, session.cwd()))
                            .unwrap_or_else(|| edit.call.title.clone().into())
                    }),
                };
                // A finished worker's line is its result: read the message
                // whole (the row's line is cut inside its report's opening tag).
                let result = (row.phase == workers::Phase::Done)
                    .then(|| {
                        session
                            .messages()
                            .iter()
                            .rev()
                            .find(|message| message.kind == MessageKind::Result && *message.from == *agent.name)
                            .map(|message| plain_line(&message.body))
                    })
                    .flatten()
                    .filter(|line| !line.is_empty());
                let line: SharedString = result.unwrap_or_else(|| plain_line(&row.line)).into();
                snaps.push(AgentSnap {
                    key: AgentKey {
                        session: id,
                        worker: Some(worker_name),
                    },
                    name: name.clone(),
                    label: format!("{name} · {}", agent.name).into(),
                    activity: line.clone(),
                    detail: line,
                    state,
                    progress,
                    cost: agent.usage.cost_usd,
                    elapsed: session.subagent_span(&agent.id).map(|(start, end)| {
                        end.unwrap_or_else(Instant::now).saturating_duration_since(start)
                    }),
                    approval: None,
                    edits,
                });
            }
        }
        self.plans.retain(|id, _| self.sessions.contains_key(id));
        snaps
    }

    /// The share of the session's latest plan that is done, cached by the
    /// transcript's length.
    fn plan_progress(&mut self, id: u64, session: &AgentSession) -> Option<f32> {
        let len = session.items().len();
        if let Some((seen, progress)) = self.plans.get(&id)
            && *seen == len
        {
            return *progress;
        }
        let progress = plan_of(session.items());
        self.plans.insert(id, (len, progress));
        progress
    }

    /// Turn an event into a toast (and a Windows notification when a
    /// full-screen app hides the dock).
    fn announce(&mut self, event: DockEvent, cx: &mut Context<Self>) {
        // Dove's window is up and says it itself.
        if !self.visible {
            return;
        }
        let notify = self.settings.notify;
        let (kind, key) = match &event {
            DockEvent::NeedsYou { key, .. } if notify.needs_you => (None, key.clone()),
            DockEvent::Done(key) if notify.done => (Some(ToastKind::Done), key.clone()),
            DockEvent::Failed(key) if notify.failed => (Some(ToastKind::Failed), key.clone()),
            DockEvent::Edited { key, .. } if notify.every_edit => (Some(ToastKind::Edit), key.clone()),
            _ => return,
        };
        let Some(snap) = self.all.iter().find(|snap| snap.key == key) else {
            return;
        };
        let (title, detail): (SharedString, SharedString) = match &event {
            DockEvent::NeedsYou { .. } => {
                let question = snap.approval.as_ref();
                (
                    format!("{} needs you", snap.label).into(),
                    question
                        .map(|question| question.detail.clone().unwrap_or_else(|| question.title.clone()))
                        .unwrap_or_default(),
                )
            }
            DockEvent::Done(_) => {
                let stats = (snap.edits.added + snap.edits.removed > 0)
                    .then(|| format!("+{} −{} · ", snap.edits.added, snap.edits.removed))
                    .unwrap_or_default();
                (format!("{} finished", snap.label).into(), format!("{stats}{}", snap.activity).into())
            }
            DockEvent::Failed(_) => (format!("{} failed", snap.label).into(), snap.activity.clone()),
            DockEvent::Edited { file, added, removed, .. } => {
                let counts = (added + removed > 0)
                    .then(|| format!("+{added} −{removed}"))
                    .unwrap_or_else(|| snap.label.to_string());
                (
                    format!("edited {}", file.clone().unwrap_or_else(|| "a file".into())).into(),
                    format!("{} · {counts}", snap.label).into(),
                )
            }
        };
        if self.visible
            && self.settings.windows_notifications
            && let Some(native) = self.native
            && platform::fullscreen_app()
        {
            let (title, body) = (title.to_string(), detail.to_string());
            cx.spawn(async move |_, _| platform::notify(native, &title, &body)).detach();
        }
        let Some(kind) = kind else {
            // Questions show as the live approval toast.
            return;
        };
        self.toasts.push(Toast {
            id: self.next_toast,
            kind,
            key,
            title,
            detail,
            born: Instant::now(),
        });
        self.next_toast += 1;
        if self.toasts.len() > MAX_TOASTS {
            self.toasts.remove(0);
        }
    }

    // Geometry.

    fn monitor(&self) -> Option<&Monitor> {
        let by_id = |id: &str| self.monitors.iter().find(|monitor| monitor.id == id);
        self.settings
            .monitor
            .as_deref()
            .and_then(by_id)
            .or_else(|| self.monitors.first())
    }

    fn placement(&self) -> Placement {
        let placement = self.monitor().map_or_else(Placement::default, |monitor| self.settings.placement(&monitor.id));
        // With snapping off, a snapped spot is kept but never vertical.
        match placement {
            Placement::Snapped(point) if !self.settings.snap && point.is_vertical() => {
                let monitor = self.monitor();
                let size = self.bar_size(Orientation::Horizontal, monitor.map_or(1., |monitor| monitor.scale));
                monitor.map_or(placement, |monitor| snap::free_placement(monitor, &snap::place(monitor, placement, size)))
            }
            placement => placement,
        }
    }

    /// The bar's size in physical pixels at `scale`: as measured, else as
    /// the frames draw it.
    fn bar_size(&self, orientation: Orientation, scale: f32) -> (f32, f32) {
        let factor = self.settings.size.factor();
        let measured = match orientation {
            Orientation::Horizontal => self.measured[0].get(),
            Orientation::Vertical => self.measured[1].get(),
        };
        let (w, h) = measured.unwrap_or_else(|| match orientation {
            Orientation::Horizontal => (BAR_GUESS.0 * factor, BAR_GUESS.1 * factor),
            Orientation::Vertical => {
                // Padding, mark, divider, avatars, `+N` and the dot.
                let avatars = self.model.avatars.max(1) as f32;
                let extra = (self.model.overflow > 0) as u8 as f32;
                let dot = (self.model.needs_you > 0) as u8 as f32;
                let h = 20. + 32. + 10. + 1. + 10. + (avatars + extra) * AVATAR + (avatars + extra - 1.) * 6. + dot * 18. + 2.;
                (52. * factor, h * factor)
            }
        });
        (w * scale, h * scale)
    }

    fn reach(&self, scale: f32) -> Reach {
        let factor = self.settings.size.factor() * scale;
        Reach {
            width: PANEL_W * factor,
            height: (REACH_H + CARD_GAP) * factor,
            side: (PANEL_W + SIDE_GAP) * factor,
        }
    }

    /// Where everything is, with room around it for the cards' shadows
    /// (the window is transparent there and takes no clicks).
    fn geometry(&self, scale: f32) -> Geometry {
        let mut geometry = self.tight_geometry(scale);
        let margin = SHADOW_ROOM * self.settings.size.factor() * self.monitor().map_or(scale, |monitor| monitor.scale);
        let room = Rect::new(
            geometry.window.x - margin,
            geometry.window.y - margin,
            geometry.window.w + 2. * margin,
            geometry.window.h + 2. * margin,
        );
        geometry.window = match snap::monitor_at(&self.monitors, geometry.bar.center()).map(|ix| self.monitors[ix].bounds) {
            Some(bounds) => {
                let x = room.x.max(bounds.x);
                let y = room.y.max(bounds.y);
                Rect::new(x, y, room.right().min(bounds.right()) - x, room.bottom().min(bounds.bottom()) - y)
            }
            None => room,
        };
        geometry
    }

    fn tight_geometry(&self, scale: f32) -> Geometry {
        if let Some(drag) = &self.drag {
            return Geometry {
                window: drag.rect,
                bar: drag.rect,
                orientation: Orientation::Horizontal,
                side: Side::Up,
                align: Align::Center,
                bare: true,
            };
        }
        if let Some(settle) = &self.settle {
            let t = if settle.duration.is_zero() {
                1.
            } else {
                ease_out(settle.since.elapsed().as_secs_f32() / settle.duration.as_secs_f32())
            };
            let lerp = |a: f32, b: f32| a + (b - a) * t;
            let bar = Rect::new(
                lerp(settle.from.x, settle.to.x),
                lerp(settle.from.y, settle.to.y),
                settle.to.w,
                settle.to.h,
            );
            return Geometry {
                window: bar,
                bar,
                orientation: Orientation::Horizontal,
                side: Side::Up,
                align: Align::Center,
                bare: true,
            };
        }
        let placement = self.placement();
        let orientation = placement.orientation();
        let Some(monitor) = self.monitor() else {
            let (w, h) = self.bar_size(orientation, scale);
            let bar = Rect::new(0., 0., w, h);
            return Geometry {
                window: bar,
                bar,
                orientation,
                side: Side::Up,
                align: Align::Center,
                bare: true,
            };
        };
        let size = self.bar_size(orientation, monitor.scale);
        let bar = snap::place(monitor, placement, size);
        let frame = snap::frame(monitor, &bar, orientation, self.reach(monitor.scale));
        Geometry {
            window: frame.window,
            bar,
            orientation,
            side: frame.side,
            align: frame.align,
            bare: false,
        }
    }

    /// The bar's place on screen now, physical pixels.
    fn bar_rect(&self, scale: f32) -> Rect {
        self.geometry(scale).bar
    }

    // Hover.

    fn set_hover_bar(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hover_bar = hovered;
        self.update_expand(cx);
    }

    fn set_hover_panel(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hover_panel = hovered;
        self.update_expand(cx);
    }

    /// Open when the pointer is over the bar or the panel, and once open it
    /// stays while the steer field is in use ([`Self::steer_in_use`]). The
    /// hover listeners ignore the keyboard (`InputModalityIndependent`):
    /// GPUI's default reports a pointer resting on the panel as gone at the
    /// first key typed, so typing, or sending with Enter, folded the panel
    /// whenever the field didn't count as focused (its window inactive).
    fn update_expand(&mut self, cx: &mut Context<Self>) {
        let hovered = (self.hover_bar || self.hover_panel) && self.drag.is_none() && self.settle.is_none();
        let wanted = hovered || (self.expanded.on && self.steer_in_use());
        if wanted == self.expanded.on {
            self.hover_task = None;
            return;
        }
        let delay = if wanted { EXPAND_DELAY } else { COLLAPSE_DELAY };
        self.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| this.set_expanded(wanted, cx));
        }));
    }

    fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if !expanded && self.steer_in_use() {
            return;
        }
        self.hover_task = None;
        self.expanded.set(expanded, motion::duration(FADE, cx));
        if expanded {
            self.side_card = None;
        }
        cx.notify();
    }

    /// The steer field has the keys or holds a draft: the panel stays open.
    fn steer_in_use(&self) -> bool {
        self.steer_has_focus || self.steer_holds
    }

    fn hover_avatar(&mut self, ix: usize, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.side_task = None;
            if self.side_card != Some(ix) {
                self.side_card = Some(ix);
                self.side_presence = Presence {
                    on: true,
                    since: Instant::now(),
                };
            }
            cx.notify();
        } else if self.side_card == Some(ix) {
            self.schedule_side_hide(cx);
        }
    }

    fn schedule_side_hide(&mut self, cx: &mut Context<Self>) {
        self.side_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COLLAPSE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if !this.hover_card {
                    this.side_presence.set(false, motion::duration(FADE, cx));
                    cx.notify();
                }
            });
        }));
    }

    // Drag.

    fn press(&mut self, window: &Window, _: &mut Context<Self>) {
        self.dragged = false;
        let Some(cursor) = platform::cursor() else {
            return;
        };
        self.press = Some(Press {
            cursor,
            bar: self.bar_rect(window.scale_factor()),
        });
    }

    fn pointer_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cursor) = platform::cursor() else {
            return;
        };
        if self.drag.is_none() {
            let Some(press) = self.press else {
                return;
            };
            let slop = DRAG_SLOP * window.scale_factor();
            if (cursor.0 - press.cursor.0).abs() < slop && (cursor.1 - press.cursor.1).abs() < slop {
                return;
            }
            self.begin_drag(press, window);
        }
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        drag.rect.x = cursor.0 - drag.grab.0;
        drag.rect.y = cursor.1 - drag.grab.1;
        let rect = drag.rect;
        let scale_of = |monitors: &[Monitor]| {
            snap::monitor_at(monitors, cursor).map_or(1., |ix| monitors[ix].scale)
        };
        let target_scale = scale_of(&self.monitors);
        let vertical = self.bar_size(Orientation::Vertical, target_scale);
        let target = snap::resolve(&self.monitors, cursor, &rect, vertical, self.settings.snap);
        if let Some(drag) = self.drag.as_mut() {
            drag.target = target;
        }
        self.update_overlay(window, cx);
        cx.notify();
    }

    fn begin_drag(&mut self, press: Press, window: &mut Window) {
        let scale = window.scale_factor();
        let (w, h) = self.bar_size(Orientation::Horizontal, scale);
        let grab = (
            (press.cursor.0 - press.bar.x).clamp(0., w),
            (press.cursor.1 - press.bar.y).clamp(0., h),
        );
        // From the vertical bar the pointer keeps to the mark's end.
        let grab = if press.bar.h > h { (grab.0.min(h / 2.), grab.1.min(h / 2.)) } else { grab };
        self.drag = Some(Drag {
            grab,
            rect: Rect::new(press.cursor.0 - grab.0, press.cursor.1 - grab.1, w, h),
            target: None,
        });
        self.dragged = true;
        self.hover_task = None;
        self.expanded = Presence::hidden();
        self.side_card = None;
        self.settle = None;
    }

    fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.press = None;
        let Some(drag) = self.drag.take() else {
            return;
        };
        self.hide_overlay(cx);
        let Some(target) = drag.target else {
            cx.notify();
            return;
        };
        let Some(monitor) = self.monitors.get(target.monitor).cloned() else {
            return;
        };
        let duration = motion::duration(SETTLE, cx);
        if target.placement.orientation() == Orientation::Horizontal && !duration.is_zero() {
            self.settle = Some(Settle {
                from: drag.rect,
                to: target.rect,
                since: Instant::now(),
                duration,
            });
        } else {
            self.shown = Presence {
                on: true,
                since: Instant::now(),
            };
        }
        self.settings.monitor = Some(monitor.id.clone());
        self.settings.positions.insert(monitor.id.clone(), target.placement);
        DesktopDock::save_position(monitor.id, target.placement, cx);
        let _ = window;
        cx.notify();
    }

    fn update_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        let Some(cursor) = platform::cursor() else {
            return;
        };
        let Some(ix) = snap::monitor_at(&self.monitors, cursor) else {
            return;
        };
        let monitor = self.monitors[ix].clone();
        let scale = monitor.scale;
        let to_bounds = |rect: &Rect| {
            Bounds::new(
                point(px((rect.x - monitor.work.x) / scale), px((rect.y - monitor.work.y) / scale)),
                size(px(rect.w / scale), px(rect.h / scale)),
            )
        };
        let target = drag.target.filter(|target| target.monitor == ix);
        let ghost = target.map_or(drag.rect, |target| target.rect);
        let placement = target.map(|target| target.placement);
        let (cx_ghost, cy_ghost) = ghost.center();
        let state = OverlayState {
            guide: to_bounds(&monitor.guide()),
            ghost: to_bounds(&ghost),
            point: match placement {
                Some(Placement::Snapped(point)) => Some(point),
                _ => None,
            },
            snap: self.settings.snap,
            bar: to_bounds(&drag.rect),
            at: (
                ((cx_ghost - monitor.work.x) / scale).round() as i32,
                ((cy_ghost - monitor.work.y) / scale).round() as i32,
            ),
            label: placement.map_or("free", Placement::label),
            factor: self.settings.size.factor(),
        };
        let dock = self.native;
        match &self.overlay {
            Some((_, overlay, native)) => {
                overlay.update(cx, |overlay, cx| overlay.set_state(state, cx));
                if self.overlay_monitor != Some(ix)
                    && let Some(native) = *native
                {
                    self.overlay_monitor = Some(ix);
                    let work = monitor.work;
                    cx.spawn(async move |_, _| {
                        platform::set_rect(native, work);
                        platform::show(native, true);
                        if let Some(dock) = dock {
                            platform::set_topmost(dock, true);
                        }
                    })
                    .detach();
                }
            }
            None => {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(monitor.work.x / scale), px(monitor.work.y / scale)),
                        size(px(monitor.work.w / scale), px(monitor.work.h / scale)),
                    ))),
                    titlebar: None,
                    focus: false,
                    show: false,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    app_id: Some("dove".into()),
                    inactive_frame_interval: None,
                    ..WindowOptions::default()
                };
                let mut overlay_native = None;
                let opened = gpui_kit::open_window(options, cx, |window, cx| {
                    overlay_native = platform::native(window);
                    if let Some(native) = overlay_native {
                        platform::install_click_through(native);
                    }
                    cx.new(|cx| {
                        let mut overlay = SnapOverlay::new();
                        overlay.set_state(state, cx);
                        overlay
                    })
                });
                match opened {
                    Ok((handle, overlay)) => {
                        self.overlay = Some((handle, overlay, overlay_native));
                        self.overlay_monitor = Some(ix);
                        if let Some(native) = overlay_native {
                            let work = monitor.work;
                            cx.spawn(async move |_, _| {
                                platform::clear_backdrop(native);
                                platform::set_rect(native, work);
                                platform::show(native, true);
                                if let Some(dock) = dock {
                                    platform::set_topmost(dock, true);
                                }
                            })
                            .detach();
                        }
                    }
                    Err(err) => log::warn!("desktop dock: could not open the snap guides: {err:#}"),
                }
            }
        }
        let _ = window;
    }

    fn hide_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay_monitor = None;
        if let Some((_, _, Some(native))) = &self.overlay {
            let native = *native;
            cx.spawn(async move |_, _| platform::show(native, false)).detach();
        }
    }

    /// Close the snap guides' window (the dock is going away).
    pub fn close_overlay(&mut self, cx: &mut App) {
        if let Some((handle, _, _)) = self.overlay.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    // Actions.

    fn double_click(&mut self, cx: &mut Context<Self>) {
        let how = match self.settings.double_click {
            DoubleClick::LastSize => Restore::LastSize,
            DoubleClick::Maximized => Restore::Maximized,
            DoubleClick::AgentsManager => Restore::AgentsManager,
        };
        DesktopDock::restore_main(how, cx);
    }

    fn open_agent(&mut self, key: &AgentKey, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(&key.session).cloned() {
            DesktopDock::open_agent(session, key.worker.clone(), cx);
        }
    }

    fn respond(&mut self, session: u64, approval: Arc<str>, option: Arc<str>, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(&session) {
            session.update(cx, |session, cx| session.respond(approval, option, cx));
        }
    }

    fn send_steer(&mut self, text: String, attachments: Vec<Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.steer_target.and_then(|id| self.sessions.get(&id)).cloned();
        let Some(session) = session.filter(|session| session.read(cx).is_live()) else {
            // Nobody to take it: it stays in the field.
            self.steer.update(cx, |steer, cx| steer.restore(text, attachments, window, cx));
            return;
        };
        // A steer while it works; idle, it starts a turn.
        session.update(cx, |session, cx| session.steer(text, attachments, cx));
    }

    // Drawing.

    /// The glass: the theme's window colour at the opacity setting (plus
    /// `extra` for cards that carry text). Nothing blurs the desktop behind
    /// the dock, so most of what the setting lets through is held back: a
    /// sharp desktop ghosts through text (at 80% the bar is 98% opaque and
    /// the cards solid).
    fn fill(&self, t: &Tokens, extra: f32) -> Hsla {
        let alpha = if self.material.is_translucent() {
            let opacity = self.settings.opacity();
            (opacity + (1. - opacity) * 0.9 + extra).min(1.)
        } else {
            1.
        };
        Hsla { a: alpha, ..t.window_bg }
    }

    fn state_color(state: AgentState, t: &Tokens) -> Hsla {
        match state {
            AgentState::NeedsYou => t.warning,
            AgentState::Working | AgentState::Starting => t.accent,
            AgentState::Done => t.status_done,
            AgentState::Failed => t.danger,
            AgentState::Idle | AgentState::Exited => t.text_muted,
        }
    }

    fn sweep(&self, snap: &AgentSnap, cx: &App) -> Sweep {
        match snap.progress {
            Some(progress) => Sweep::Fraction(progress),
            None if snap.state.is_running() && !cx.reduce_motion() => Sweep::Spin(self.spin_since),
            None if snap.state.is_running() => Sweep::Still,
            None => Sweep::Fraction(0.),
        }
    }

    fn logo(&self, key: &AgentKey, diameter: Pixels, t: &Tokens, cx: &App) -> AnyElement {
        match self.sessions.get(&key.session) {
            Some(session) => agent_logo(session.read(cx).info(), diameter, t),
            None => div().size(diameter).rounded_full().bg(t.raised_bg).into_any_element(),
        }
    }

    /// A logo in its progress ring.
    fn avatar(&self, snap: &AgentSnap, k: f32, t: &Tokens, cx: &App) -> Div {
        let color = Self::state_color(snap.state, t);
        div()
            .relative()
            .flex_none()
            .size(px(AVATAR * k))
            .flex()
            .items_center()
            .justify_center()
            .child(ring::ring(px(AVATAR * k), self.sweep(snap, cx), color, t.text.opacity(0.10)))
            .child(self.logo(&snap.key, px(LOGO * k), t, cx))
    }

    /// A small rounded button: `primary` fills it with the accent.
    fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool, k: f32, t: &Tokens) -> Stateful<Div> {
        let (bg, fg, hover) = if primary {
            (t.accent, t.on_primary, t.accent.opacity(0.88))
        } else {
            (t.text.opacity(0.08), t.text, t.text.opacity(0.14))
        };
        div()
            .id(id)
            .flex_none()
            .px(px(12. * k))
            .py(px(5. * k))
            .rounded(px(9. * k))
            .bg(bg)
            .text_size(px(12. * k))
            .when(primary, |button| button.font_weight(FontWeight::SEMIBOLD))
            .text_color(fg)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .child(label.into())
    }

    /// Records `radius`-cornered bounds of the element it is placed in, for
    /// the window region, with room for its drop shadow `(y, blur)`: the
    /// region clips what the window draws as well as where it takes clicks.
    fn region_probe(&self, radius: f32, (y, blur): (f32, f32)) -> impl IntoElement + use<> {
        let region = self.region.clone();
        let k = self.settings.size.factor();
        // A shadow fades out about twice its blur radius from the card.
        let (side, top, bottom) = (2. * blur * k, (2. * blur - y).max(0.) * k, (2. * blur + y) * k);
        canvas(
            move |bounds, _, _| {
                region.borrow_mut().shapes.push(Shape::RoundRect {
                    rect: Rect::new(
                        f32::from(bounds.origin.x) - side,
                        f32::from(bounds.origin.y) - top,
                        f32::from(bounds.size.width) + 2. * side,
                        f32::from(bounds.size.height) + top + bottom,
                    ),
                    radius: radius + side,
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    /// Records the bar's size, asking for another frame when it changed.
    fn bar_probe(&self, orientation: Orientation) -> impl IntoElement + use<> {
        let cell = match orientation {
            Orientation::Horizontal => self.measured[0].clone(),
            Orientation::Vertical => self.measured[1].clone(),
        };
        canvas(
            move |bounds, window, _| {
                let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                if cell.get() != Some(size) {
                    cell.set(Some(size));
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn render_bar(&self, geometry: &Geometry, k: f32, t: &Tokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let vertical = geometry.orientation == Orientation::Vertical;
        let model = &self.model;
        let mark = div()
            .id("dock-mark")
            .flex_none()
            .size(px(32. * k))
            .rounded(px(10. * k))
            .bg(t.raised_bg)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(img(t.brand_mark).w(px(22. * k)).h(px(20.8 * k)))
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if this.dragged {
                    return;
                }
                if event.click_count() >= 2 {
                    this.double_click(cx);
                } else {
                    DesktopDock::restore_main(Restore::LastSize, cx);
                }
            }))
            .when(vertical, |mark| {
                mark.hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.set_hover_bar(*hovered, cx)))
            });
        let divider = if vertical {
            div().flex_none().w(px(22. * k)).h(px(1.)).bg(t.text.opacity(0.12))
        } else {
            div().flex_none().w(px(1.)).h(px(26. * k)).bg(t.text.opacity(0.12))
        };
        let avatars = model.agents.iter().take(model.avatars).enumerate().map(|(ix, snap)| {
            let key = snap.key.clone();
            self.avatar(snap, k, t, cx)
                .id(("dock-avatar", ix))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if !this.dragged {
                        this.open_agent(&key, cx);
                    }
                }))
                .when(vertical, |avatar| {
                    avatar.on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.hover_avatar(ix, *hovered, cx)))
                })
        });
        let more = (model.overflow > 0).then(|| {
            div()
                .id("dock-more")
                .flex_none()
                .size(px(AVATAR * k))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if !this.dragged {
                        this.set_expanded(true, cx);
                    }
                }))
                .child(
                    div()
                        .size(px(LOGO * k))
                        .rounded_full()
                        .bg(t.text.opacity(0.08))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11. * k))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(format!("+{}", model.overflow)),
                )
        });
        let rings = if vertical {
            v_flex().flex_none().gap(px(6. * k)).items_center()
        } else {
            h_flex().flex_none().gap(px(4. * k))
        }
        .children(avatars)
        .children(more);

        let (headline, tone) = model.headline();
        let tone_color = match tone {
            Tone::NeedsYou => t.warning,
            Tone::Working => t.accent,
            Tone::Done => t.status_done,
            Tone::Quiet => t.text_muted,
        };
        let bar = if vertical {
            v_flex().py(px(10. * k)).px(px(8. * k)).gap(px(10. * k)).items_center()
        } else {
            h_flex().pl(px(8. * k)).pr(px(14. * k)).py(px(8. * k)).gap(px(10. * k))
        };
        let status = if vertical {
            (model.needs_you > 0)
                .then(|| div().flex_none().size(px(8. * k)).rounded_full().bg(t.warning))
                .map(IntoElement::into_any_element)
        } else {
            Some(
                v_flex()
                    .flex_none()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .gap(px(6. * k))
                            .child(div().flex_none().size(px(7. * k)).rounded_full().bg(tone_color))
                            .child(
                                div()
                                    .text_size(px(12.5 * k))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .whitespace_nowrap()
                                    .child(headline),
                            ),
                    )
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11. * k))
                            .text_color(t.text_secondary)
                            .whitespace_nowrap()
                            .child(model.subline(&format_cost(model.cost))),
                    )
                    .into_any_element(),
            )
        };
        bar.id("dock-bar")
            .relative()
            .flex_none()
            // A capsule, as in the frames (radius half the bar's thickness).
            .rounded(px(26. * k))
            .bg(self.fill(t, 0.))
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![drop_shadow(t, BAR_SHADOW, 0.7, k)])
            .child(self.bar_probe(geometry.orientation))
            .child(self.region_probe(26. * k, BAR_SHADOW))
            .child(mark)
            .child(divider)
            .when(model.avatars > 0, |bar| bar.child(rings))
            .children(status)
            .when(!vertical, |bar| {
                bar.hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.set_hover_bar(*hovered, cx)))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.press(window, cx)),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if this.dragged {
                    return;
                }
                if event.click_count() >= 2 {
                    this.double_click(cx);
                } else {
                    // A click opens (or closes) the panel at once.
                    let open = !this.expanded.on;
                    this.set_expanded(open, cx);
                }
            }))
    }

    /// The question card: in the panel (`toast: false`) or as the toast over
    /// the bar.
    fn render_question(
        &self,
        snap: &AgentSnap,
        question: &ApprovalSnap,
        toast: bool,
        width: f32,
        k: f32,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = snap.key.session;
        let answer = |kind: ApprovalKind, label: &'static str, primary: bool, cx: &mut Context<Self>| {
            question.option(kind).map(|option| {
                let (approval, option) = (question.id.clone(), option.id.clone());
                Self::button(
                    ElementId::NamedInteger(label.into(), session),
                    label,
                    primary,
                    k,
                    t,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.respond(session, approval.clone(), option.clone(), cx);
                }))
            })
        };
        let actions = if self.settings.approvals {
            let choices: Vec<_> = question.choices().cloned().collect();
            if choices.is_empty() {
                h_flex()
                    .w_full()
                    .gap(px(6. * k))
                    .children(answer(ApprovalKind::RejectOnce, "Deny", false, cx))
                    .when(toast, |row| row.children(answer(ApprovalKind::AllowAlways, "Always", false, cx)))
                    .child(div().flex_1())
                    .children(answer(ApprovalKind::AllowOnce, "Allow once", true, cx))
            } else {
                h_flex().w_full().gap(px(6. * k)).children(choices.into_iter().enumerate().map(|(ix, choice)| {
                    let (approval, option) = (question.id.clone(), choice.id.clone());
                    Self::button(("dock-choice", ix), choice.label.clone(), ix == 0, k, t).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.respond(session, approval.clone(), option.clone(), cx);
                        },
                    ))
                }))
            }
        } else {
            let key = snap.key.clone();
            h_flex().w_full().child(div().flex_1()).child(
                Self::button("dock-question-open", "Open in Dove", true, k, t).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_agent(&key, cx);
                    },
                )),
            )
        };
        let age = self
            .approvals_seen
            .get(&question.id)
            .map(|seen| seen.elapsed())
            .unwrap_or_default();
        let age: SharedString = if age < Duration::from_secs(60) { "now".into() } else { format_elapsed(age) };
        let title: SharedString = if toast {
            format!("{} needs you", snap.label).into()
        } else {
            question.title.clone()
        };
        let detail = question.detail.clone().or_else(|| toast.then(|| question.title.clone()));
        let header = h_flex()
            .w_full()
            .gap(px(10. * k))
            .child(self.logo(&snap.key, px(if toast { 26. } else { 24. } * k), t, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(if toast { 13. } else { 12.5 } * k))
                            .font_weight(if toast { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .text_color(t.text)
                            .truncate()
                            .child(title),
                    )
                    .children(detail.map(|detail| {
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(if toast { 11.5 } else { 11. } * k))
                            .text_color(t.text_secondary)
                            .truncate()
                            .child(detail)
                    })),
            )
            .when(toast, |header| {
                header.child(div().flex_none().text_size(px(11. * k)).text_color(t.text_muted).child(age))
            });
        let card = v_flex().w(px(width)).gap(px(if toast { 10. } else { 8. } * k));
        if toast {
            card.relative()
                .px(px(14. * k))
                .py(px(12. * k))
                .rounded(px(16. * k))
                .bg(self.fill(t, 0.1))
                .border_1()
                .border_color(t.glass_border)
                .shadow(vec![drop_shadow(t, CARD_SHADOW, 0.8, k)])
                .child(self.region_probe(16. * k, CARD_SHADOW))
                .child(header)
                .child(actions)
                .into_any_element()
        } else {
            card.p(px(10. * k))
                .rounded(px(12. * k))
                .bg(t.warning.opacity(0.12))
                .child(header)
                .child(actions)
                .into_any_element()
        }
    }

    fn render_toast(&self, toast: &Toast, width: f32, k: f32, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (icon, color) = match toast.kind {
            ToastKind::Done => (IconName::Check, t.status_done),
            ToastKind::Failed => (IconName::X, t.danger),
            ToastKind::Edit => (IconName::Pencil, t.accent),
        };
        let key = toast.key.clone();
        let age = toast.born.elapsed();
        let fade = motion::duration(FADE, cx);
        let level = if age > TOAST_LIFE {
            1. - ease_out(if fade.is_zero() { 1. } else { (age - TOAST_LIFE).as_secs_f32() / fade.as_secs_f32() })
        } else if fade.is_zero() {
            1.
        } else {
            ease_out(age.as_secs_f32() / fade.as_secs_f32())
        };
        h_flex()
            .id(("dock-toast", toast.id))
            .relative()
            .w(px(width))
            .gap(px(10. * k))
            .px(px(12. * k))
            .py(px(10. * k))
            .rounded(px(14. * k))
            .bg(self.fill(t, 0.1))
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![drop_shadow(t, CARD_SHADOW, 0.8, k)])
            .opacity(level)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_agent(&key, cx)))
            .child(self.region_probe(14. * k, CARD_SHADOW))
            .child(
                div()
                    .flex_none()
                    .size(px(26. * k))
                    .rounded_full()
                    .bg(color.opacity(0.2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(14. * k)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(12.5 * k))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .truncate()
                            .child(toast.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11. * k))
                            .text_color(t.text_muted)
                            .truncate()
                            .child(toast.detail.clone()),
                    ),
            )
            .into_any_element()
    }

    fn render_row(&self, ix: usize, snap: &AgentSnap, k: f32, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let key = snap.key.clone();
        let session = snap.key.session;
        let selected = self.steer_target == Some(session) && snap.key.worker.is_none();
        let hover = t.text.opacity(0.05);
        let second = match snap.progress {
            Some(progress) => model::percent(progress),
            None => snap.elapsed.map(format_elapsed).unwrap_or_default(),
        };
        h_flex()
            .id(("dock-row", ix))
            .flex_none()
            .w_full()
            .h(px(ROW_H * k))
            .px(px(10. * k))
            .gap(px(10. * k))
            .rounded(px(11. * k))
            .when(selected, |row| row.bg(t.text.opacity(0.07)))
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() >= 2 {
                    this.open_agent(&key, cx);
                } else {
                    this.selected = Some(session);
                    this.steer_target = this.model.steer_target(this.selected);
                    cx.notify();
                }
            }))
            .child(self.avatar(snap, k, t, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3. * k))
                    .child(
                        div()
                            .text_size(px(13. * k))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .truncate()
                            .child(snap.label.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * k))
                            .text_color(t.text_secondary)
                            .truncate()
                            .child(snap.activity.clone()),
                    ),
            )
            .child(
                v_flex()
                    .flex_none()
                    .gap(px(3. * k))
                    .items_end()
                    .font_family(t.mono_font.clone())
                    .child(
                        div()
                            .text_size(px(11.5 * k))
                            .text_color(t.text)
                            .child(snap.cost.map(format_cost).unwrap_or_else(|| "—".into())),
                    )
                    .child(div().text_size(px(11. * k)).text_color(t.text_muted).child(second)),
            )
            .into_any_element()
    }

    fn render_panel(&self, width: f32, k: f32, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let model = &self.model;
        let (project, branch) = cx
            .try_global::<PaneDeps>()
            .map(|deps| {
                let project = deps.project.read(cx);
                (project.name(), project.git().map(|git| git.branch.name.clone()))
            })
            .unwrap_or_else(|| ("Dove".into(), None));
        let agents = model.agents.len();
        let mut sub = Vec::new();
        if let Some(branch) = branch {
            sub.push(branch.to_string());
        }
        sub.push(format!("{agents} {}", plural(agents, "agent")));
        sub.push(format_cost(model.cost).to_string());
        let header = h_flex()
            .w_full()
            .gap(px(8. * k))
            .pt(px(4. * k))
            .px(px(6. * k))
            .pb(px(8. * k))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(14. * k))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .truncate()
                            .child(project),
                    )
                    .child(
                        div()
                            .text_size(px(11.5 * k))
                            .text_color(t.text_muted)
                            .truncate()
                            .child(sub.join(" · ")),
                    ),
            )
            .child(
                h_flex()
                    .id("dock-open")
                    .flex_none()
                    .gap(px(6. * k))
                    .px(px(10. * k))
                    .py(px(5. * k))
                    .rounded(px(9. * k))
                    .bg(t.text.opacity(0.08))
                    .hover({
                        let hover = t.text.opacity(0.14);
                        move |style| style.bg(hover)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| DesktopDock::restore_main(Restore::LastSize, cx)))
                    .child(Icon::new(IconName::Maximize2).size(px(13. * k)).text_color(t.text))
                    .child(div().text_size(px(12. * k)).text_color(t.text).child("Open")),
            );
        let question = model.approval();
        let asked = question.map(|(snap, _)| snap.key.clone());
        let rows: Vec<(usize, &AgentSnap)> = model
            .agents
            .iter()
            .enumerate()
            .filter(|(_, snap)| Some(&snap.key) != asked.as_ref())
            .collect();
        let list_h = rows.len().min(MAX_ROWS) as f32 * ROW_H * k;
        let list = v_flex()
            .id("dock-rows")
            .w_full()
            .h(px(list_h))
            .overflow_y_scroll()
            .children(rows.iter().map(|(ix, snap)| self.render_row(*ix, snap, k, t, cx)));

        let steer = div()
            .id("dock-steer")
            .w_full()
            .on_hover(cx.listener(|_, hovered: &bool, _, _| platform::set_click_activates(*hovered)))
            .child(self.steer.clone());
        v_flex()
            .id("dock-panel")
            .relative()
            .w(px(width))
            .p(px(10. * k))
            .gap(px(2.))
            .rounded(px(20. * k))
            .bg(self.fill(t, 0.1))
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![drop_shadow(t, PANEL_SHADOW, 0.93, k)])
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.set_hover_panel(*hovered, cx)))
            .child(self.region_probe(20. * k, PANEL_SHADOW))
            .child(header)
            .children(question.map(|(snap, question)| self.render_question(snap, question, false, width - 22. * k, k, t, cx)))
            .when(question.is_some(), |panel| panel.child(div().h(px(4. * k))))
            .child(list)
            .child(div().h(px(2. * k)))
            .child(steer)
            .into_any_element()
    }

    /// The vertical bar's hover card for avatar `ix`.
    fn render_side_card(&self, snap: &AgentSnap, k: f32, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let color = Self::state_color(snap.state, t);
        let width = SIDE_CARD_W * k;
        let progress = snap.progress.unwrap_or(0.);
        v_flex()
            .id("dock-side-card")
            .relative()
            .w(px(width))
            .gap(px(6. * k))
            .px(px(12. * k))
            .py(px(10. * k))
            .rounded(px(14. * k))
            .bg(self.fill(t, 0.1))
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![drop_shadow(t, CARD_SHADOW, 0.8, k)])
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hover_card = *hovered;
                if !*hovered {
                    this.schedule_side_hide(cx);
                } else {
                    this.side_task = None;
                }
            }))
            .child(self.region_probe(14. * k, CARD_SHADOW))
            .child(
                h_flex()
                    .gap(px(8. * k))
                    .child(self.logo(&snap.key, px(20. * k), t, cx))
                    .child(
                        div()
                            .text_size(px(12.5 * k))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .truncate()
                            .child(snap.label.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(12. * k))
                    .line_height(px(17. * k))
                    .text_color(t.text_secondary)
                    .line_clamp(3)
                    .child(snap.detail.clone()),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4. * k))
                    .rounded(px(2. * k))
                    .bg(t.text.opacity(0.08))
                    .child(
                        div()
                            .h_full()
                            .rounded(px(2. * k))
                            .bg(color)
                            .with_spring(
                                ("dock-side-progress", snap.key.session),
                                SpringAnimation::new(motion::spring_move()).to(progress),
                                move |bar, progress| bar.w(relative(progress.clamp(0., 1.))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(10. * k))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5 * k))
                            .text_color(t.text)
                            .child(snap.cost.map(format_cost).unwrap_or_else(|| "—".into())),
                    )
                    .children(snap.elapsed.map(|elapsed| {
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5 * k))
                            .text_color(t.text_muted)
                            .child(format_elapsed(elapsed))
                    }))
                    .child(
                        div()
                            .text_size(px(11. * k))
                            .text_color(t.text_muted)
                            .whitespace_nowrap()
                            .child("click to open · drag to move"),
                    ),
            )
            .into_any_element()
    }
}

/// The frames' drop shadows: `0 y blur` in the theme's shadow colour at
/// `strength` of its alpha.
fn drop_shadow(t: &Tokens, (y, blur): (f32, f32), strength: f32, k: f32) -> BoxShadow {
    BoxShadow {
        color: t.shadow.opacity(strength),
        offset: point(px(0.), px(y * k)),
        blur_radius: px(blur * k),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The session's state, amber whenever a question waits.
fn session_state(session: &AgentSession) -> AgentState {
    if session.needs_you() {
        AgentState::NeedsYou
    } else {
        status_state(session.status())
    }
}

fn status_state(status: &Status) -> AgentState {
    match status {
        Status::Starting => AgentState::Starting,
        Status::Idle => AgentState::Idle,
        Status::Working => AgentState::Working,
        Status::NeedsYou => AgentState::NeedsYou,
        Status::Done => AgentState::Done,
        Status::Failed(_) => AgentState::Failed,
        Status::Exited => AgentState::Exited,
    }
}

/// The share done of the latest plan in `items`.
fn plan_of(items: &[Item]) -> Option<f32> {
    items.iter().rev().find_map(|item| match item {
        Item::Plan { entries, .. } if !entries.is_empty() => {
            let done = entries.iter().filter(|entry| entry.status == PlanStatus::Done).count();
            Some(done as f32 / entries.len() as f32)
        }
        _ => None,
    })
}

/// The share done of a Flock run's task board (dropped tasks don't count).
fn board_progress(session: &AgentSession) -> Option<f32> {
    let board = session.board();
    let total = board.iter().filter(|task| task.status != TaskState::Dropped).count();
    (total > 0).then(|| {
        let done = board.iter().filter(|task| task.status == TaskState::Done).count();
        done as f32 / total as f32
    })
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 { word.to_string() } else { format!("{word}s") }
}

fn first_line(text: &str) -> String {
    text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim().to_string()
}

/// `path` relative to `cwd`, with `/` separators.
fn relative_path(path: &std::path::Path, cwd: &std::path::Path) -> SharedString {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
        .into()
}

impl Render for DockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let scale = window.scale_factor();
        let k = self.settings.size.factor();
        let fade = motion::duration(FADE, cx);

        // Finish the glide after a drop.
        if let Some(settle) = self.settle
            && settle.since.elapsed() >= settle.duration
        {
            self.settle = None;
            self.applied_window = None;
        }
        super::transparent_root(window, cx);
        let geometry = self.geometry(scale);
        let placeholder: SharedString = match self.steer_target.and_then(|session| self.model.session(session)) {
            Some(snap) => format!("Steer {}…", snap.name).into(),
            None => "No agent to steer".into(),
        };
        if placeholder != self.steer_placeholder {
            let can_send = self.steer_target.is_some_and(|session| self.model.session(session).is_some());
            self.steer_placeholder = placeholder.clone();
            self.steer.update(cx, |steer, cx| {
                steer.set_placeholder(placeholder, window, cx);
                steer.set_can_send(can_send, cx);
            });
        }
        self.steer.update(cx, |steer, cx| steer.set_scale(k, cx));
        if self.visible && self.applied_window != Some(geometry.window) {
            self.applied_window = Some(geometry.window);
            if let Some(native) = self.native {
                let rect = geometry.window;
                cx.spawn(async move |_, _| platform::set_rect(native, rect)).detach();
            }
        }
        let animating = self.settle.is_some()
            || !self.expanded.settled(fade)
            || !self.side_presence.settled(fade)
            || !self.shown.settled(fade)
            || !self.toasts.is_empty();
        if animating {
            window.request_animation_frame();
        }

        // Logical position of a physical rectangle in the window. The window's
        // own scale is the monitor's.
        let local = |rect: &Rect| {
            (
                (rect.x - geometry.window.x) / scale,
                (rect.y - geometry.window.y) / scale,
                rect.w / scale,
                rect.h / scale,
            )
        };
        let (bar_x, bar_y, bar_w, bar_h) = local(&geometry.bar);
        let (_, _, window_w, window_h) = local(&geometry.window);
        self.region.borrow_mut().shapes.clear();

        let shown = self.shown.level(fade);
        let mut root = div()
            .id("desktop-dock")
            .relative()
            .size_full()
            .opacity(shown);

        let bar = self.render_bar(&geometry, k, &t, cx);
        root = root.child(div().absolute().left(px(bar_x)).top(px(bar_y)).child(bar));

        if !geometry.bare {
            let gap = CARD_GAP * k;
            match geometry.orientation {
                Orientation::Horizontal => {
                    let expanded = self.expanded.level(fade);
                    // Cards line up with the bar: its left edge, centre or right edge.
                    let place_x = |width: f32| {
                        let x = match geometry.align {
                            Align::Start => bar_x,
                            Align::Center => bar_x + bar_w / 2. - width / 2.,
                            Align::End => bar_x + bar_w - width,
                        };
                        x.min(window_w - width).max(0.)
                    };
                    let up = geometry.side == Side::Up;
                    let stack = |child: AnyElement, width: f32, lift: f32| {
                        let x = place_x(width);
                        let column = div().absolute().left(px(x)).w(px(width));
                        let column = if up {
                            column.bottom(px(window_h - bar_y + gap - lift))
                        } else {
                            column.top(px(bar_y + bar_h + gap - lift))
                        };
                        column.child(child)
                    };
                    if expanded > 0. {
                        let width = PANEL_W * k;
                        // It grows out of the bar.
                        let lift = (1. - expanded) * 8.;
                        let panel = self.render_panel(width, k, &t, cx);
                        root = root.child(stack(div().opacity(expanded).child(panel).into_any_element(), width, lift));
                    } else {
                        let width = TOAST_W * k;
                        let mut cards: Vec<AnyElement> = Vec::new();
                        if self.settings.notify.needs_you
                            && let Some((snap, question)) = self.model.approval()
                        {
                            cards.push(self.render_question(snap, question, true, width, k, &t, cx));
                        }
                        let toasts = self.toasts.clone();
                        for toast in &toasts {
                            cards.push(self.render_toast(toast, width, k, &t, cx));
                        }
                        if !cards.is_empty() {
                            // The nearest card sits next to the bar.
                            if up {
                                cards.reverse();
                            }
                            let column = v_flex().gap(px(10. * k)).children(cards);
                            root = root.child(stack(column.into_any_element(), width, 0.));
                        }
                    }
                }
                Orientation::Vertical => {
                    let left = geometry.side == Side::Left;
                    let side_x = |width: f32| {
                        if left { bar_x - SIDE_GAP * k - width } else { bar_x + bar_w + SIDE_GAP * k }
                    };
                    let expanded = self.expanded.level(fade);
                    if expanded > 0. {
                        let width = PANEL_W * k;
                        let panel = self.render_panel(width, k, &t, cx);
                        let top = bar_y.min(window_h - REACH_H * k).max(0.);
                        root = root.child(
                            div()
                                .absolute()
                                .left(px(side_x(width)))
                                .top(px(top))
                                .opacity(expanded)
                                .child(panel),
                        );
                    } else if let Some(ix) = self.side_card
                        && let Some(snap) = self.model.agents.get(ix).cloned()
                    {
                        let level = self.side_presence.level(fade);
                        if level > 0. {
                            let width = SIDE_CARD_W * k;
                            // Centred on the avatar: padding, mark, gap, divider, gap.
                            let avatar_y = bar_y + (1. + 10. + 32. + 10. + 1. + 10.) * k + ix as f32 * (AVATAR + 6.) * k + AVATAR * k / 2.;
                            let card_h = 104. * k;
                            let top = (avatar_y - card_h / 2.).min(window_h - card_h).max(0.);
                            let card = self.render_side_card(&snap, k, &t, cx);
                            root = root.child(
                                div()
                                    .absolute()
                                    .left(px(side_x(width)))
                                    .top(px(top))
                                    .opacity(level)
                                    .child(card),
                            );
                            // The pointer from the card to the avatar.
                            let tip_x = if left { bar_x - SIDE_GAP * k + 9. * k } else { bar_x + bar_w + SIDE_GAP * k - 9. * k };
                            let base_x = if left { tip_x - 7. * k } else { tip_x + 7. * k };
                            let points = vec![
                                (base_x, avatar_y - 6. * k),
                                (tip_x, avatar_y),
                                (base_x, avatar_y + 6. * k),
                            ];
                            if level > 0.5 {
                                self.region.borrow_mut().shapes.push(Shape::Polygon(points.clone()));
                            }
                            let fill = self.fill(&t, 0.1);
                            root = root.child(
                                canvas(
                                    |_, _, _| {},
                                    move |_, _, window, _| {
                                        let mut path = PathBuilder::fill();
                                        path.move_to(point(px(points[0].0), px(points[0].1)));
                                        path.line_to(point(px(points[1].0), px(points[1].1)));
                                        path.line_to(point(px(points[2].0), px(points[2].1)));
                                        path.close();
                                        if let Ok(path) = path.build() {
                                            window.paint_path(path, fill);
                                        }
                                    },
                                )
                                .absolute()
                                .inset_0()
                                .opacity(level),
                            );
                        }
                    }
                    // Toasts beside the bar, under its bottom when there is room.
                    let width = SIDE_CARD_W * k;
                    let mut cards: Vec<AnyElement> = Vec::new();
                    if expanded == 0.
                        && self.settings.notify.needs_you
                        && let Some((snap, question)) = self.model.approval()
                    {
                        cards.push(self.render_question(snap, question, true, width, k, &t, cx));
                    }
                    let toasts = self.toasts.clone();
                    for toast in &toasts {
                        cards.push(self.render_toast(toast, width, k, &t, cx));
                    }
                    if !cards.is_empty() && expanded == 0. {
                        let below = bar_y + bar_h + 22. * k;
                        let column = div().absolute().left(px(side_x(width))).w(px(width));
                        let column = if below + 200. * k < window_h {
                            column.top(px(below))
                        } else {
                            column.bottom(px((window_h - bar_y - bar_h).max(0.)))
                        };
                        root = root.child(column.child(v_flex().gap(px(10. * k)).children(cards)));
                    }
                }
            }
        }

        // A press on the bar follows the pointer wherever it goes: the window
        // trails it (and the mouse is captured), so listen to the whole
        // window, not to an element under the pointer.
        let view = cx.entity().downgrade();
        root = root.child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let moved = view.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture && event.pressed_button == Some(MouseButton::Left) {
                            let _ = moved.update(cx, |this, cx| this.pointer_moved(window, cx));
                        }
                    });
                    let released = view.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            let _ = released.update(cx, |this, cx| this.release(window, cx));
                        }
                    });
                },
            )
            .absolute()
            .size_0(),
        );

        // Hand the shapes laid out this frame to the window region.
        let region = self.region.clone();
        let native = self.native;
        root.child(
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    let scale = window.scale_factor();
                    let mut region = region.borrow_mut();
                    let shapes = std::mem::take(&mut region.shapes);
                    if region.applied.as_ref().is_some_and(|(applied, at)| *applied == shapes && *at == scale) {
                        return;
                    }
                    region.applied = Some((shapes.clone(), scale));
                    if let Some(native) = native {
                        cx.spawn(async move |_| platform::set_region(native, &shapes, scale)).detach();
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}
