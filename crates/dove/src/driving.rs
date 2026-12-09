//! What dove shows while an agent drives input outside it (the `computer`
//! tool clicking, typing, focusing a window or touching the clipboard),
//! after `design/agent-tools/computer-use-heads-up.png` and
//! `computer-use-driving.png`:
//!
//! - before an agent first acts on a window, the heads-up ([`heads_up`]):
//!   a card in the bottom-right corner with a countdown, and the window's
//!   dashed outline;
//! - while it drives, a bar at the top of the primary screen ("Flock is
//!   typing in …", Esc, Stop), the driven window's glowing outline with
//!   Flock's cursor ([`overlay`]), and the step list ([`steps`]).
//!
//! Each is its own always-on-top window that never takes the focus (the
//! agent's keys must keep reaching the window it drives); the outline's
//! takes no input at all. They follow
//! `dove_agent::tools::computer::driving`: they open with the first op,
//! stay a few seconds after the last one (an agent drives in several
//! calls) and close; nothing draws or ticks once they are gone. Stop, or
//! Esc pressed anywhere while the bar shows, fails every op in flight
//! ([`driving::stop`]) and stops the turn of the agent that drove: the
//! session's own, or a Flock worker's alone (its lead reads that the user
//! stopped it). Enter in dove's window while the heads-up shows starts it.
//! Under automation with `DOVE_AUTOMATION_SCREEN` (the windows off the
//! monitors) Esc isn't taken globally: Stop alone stops ([`place`]).

mod heads_up;
mod overlay;
pub(crate) mod place;
mod steps;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::tools::computer::driving::{self, Driving, Rect as Frame, Target};
use dove_agents::Command;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::{
    heads_up::HeadsUpCard,
    overlay::{DriveOverlay, Mode},
    steps::{StepLog, StepsToast},
};
use crate::{
    agents::{AgentSession, AgentStore},
    desktop_dock::{platform, snap::Rect},
    motion,
    theme::{Tokens, tokens},
};

/// How long the bar stays after the last op.
const LINGER: Duration = Duration::from_secs(4);
/// The bar, logical pixels.
const WIDTH: f32 = 520.;
const HEIGHT: f32 = 44.;
/// How often the outline checks where the driven window is.
const TRACK: Duration = Duration::from_millis(50);
/// How long an op reads as live at least ("Flock is clicking in …").
const HOLD: Duration = Duration::from_millis(1500);

struct GlobalIndicator(Entity<DrivingIndicator>);

impl Global for GlobalIndicator {}

/// Who an op's call belongs to: the session, the worker in it (`None`: the
/// session's own agent), and what the design shows of them.
#[derive(Clone)]
pub(crate) struct Who {
    pub session: Entity<AgentSession>,
    pub worker: Option<Arc<str>>,
    /// `Worker`, `Flock`.
    pub name: SharedString,
    /// Its task, short: `save a hello note` (empty when unknown).
    pub task: SharedString,
}

/// `text`'s first line, at most 48 characters.
fn short(text: &str) -> SharedString {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    if line.chars().count() <= 48 {
        return line.to_owned().into();
    }
    format!("{}…", line.chars().take(47).collect::<String>()).into()
}

/// The session (and worker) a call is in: `agent` names the worker making
/// it (`None`: the session's own agent), `item_id` its transcript item (ids
/// are unique within one agent only).
pub(crate) fn who(item_id: &str, agent: Option<&str>, cx: &App) -> Option<Who> {
    let store = AgentStore::global(cx);
    let sessions = store.read(cx).sessions();
    let Some(agent) = agent else {
        let session = sessions.iter().find(|session| session.read(cx).item_index(item_id).is_some())?;
        let read = session.read(cx);
        let task = if read.has_title() { short(&read.title()) } else { SharedString::default() };
        return Some(Who { session: session.clone(), worker: None, name: read.info().name.to_string().into(), task });
    };
    // The session whose worker has the item, else one with a worker of
    // that name (its transcript may not have the item yet).
    let has_item = |session: &Entity<AgentSession>| {
        session.read(cx).worker_session(agent).is_some_and(|worker| worker.read(cx).item_index(item_id).is_some())
    };
    let named = |session: &Entity<AgentSession>| session.read(cx).subagents().iter().any(|sub| sub.name == agent);
    let session = sessions.iter().find(|session| has_item(session)).or_else(|| sessions.iter().find(|session| named(session)))?;
    let task = session.read(cx).subagents().iter().find(|sub| sub.name == agent).map(|sub| short(&sub.task)).unwrap_or_default();
    Some(Who { session: session.clone(), worker: Some(agent.into()), name: agent.to_owned().into(), task })
}

/// An op's key in the step list and the outline: item ids repeat across agents.
fn op_key(op: &Driving) -> String {
    format!("{}/{}", op.agent.as_deref().unwrap_or_default(), op.item_id)
}

/// The cards' surface: the panel, opaque (they float over other apps), a
/// hairline, round corners.
pub(crate) fn card(t: &Tokens) -> Div {
    v_flex()
        .bg(Hsla { a: 1., ..t.panel_bg })
        .border_1()
        .border_color(t.border_strong)
        .rounded(px(16.))
        .overflow_hidden()
}

/// What an op does, as the outline's label says it: `typing`.
fn verb(op: &str) -> &'static str {
    match op {
        "focus" => "focusing",
        "click" => "clicking",
        "move" => "pointing",
        "drag" => "dragging",
        "scroll" => "scrolling",
        "type" => "typing",
        "key" => "pressing keys",
        "clipboard_get" | "clipboard_set" => "using the clipboard",
        _ => "driving",
    }
}

/// The bar's text: what the newest op does (live) or that Flock drives,
/// and the window's title, shown bold (`None`: the clipboard, or nothing).
fn caption(driving: &[Driving], live: bool) -> (String, Option<String>) {
    let Some(newest) = driving.last() else {
        return ("An agent is driving input".into(), None);
    };
    let window = newest.target.is_some().then(|| newest.window.clone()).filter(|window| !window.is_empty());
    if !live {
        return ("Flock is driving".into(), window);
    }
    match newest.op {
        "clipboard_get" => ("Flock is reading the clipboard".into(), None),
        "clipboard_set" => ("Flock is setting the clipboard".into(), None),
        "focus" => ("Flock is focusing".into(), window),
        op => (format!("Flock is {} in", verb(op)), window),
    }
}

/// A driving window GPUI opened, with its native handles.
struct Opened<V> {
    handle: AnyWindowHandle,
    view: Entity<V>,
    native: Option<platform::Native>,
    /// Where it is, physical pixels.
    rect: Rect,
}

/// The outline's window: which window it follows, and the op it last showed.
struct Outline {
    window: Opened<DriveOverlay>,
    target: isize,
    frame: Frame,
    scale: f32,
    call: Option<String>,
    _track: Task<()>,
}

/// Opens and closes the driving windows as ops and heads-ups come and go.
pub struct DrivingIndicator {
    bar: Option<(AnyWindowHandle, Entity<DrivingBar>)>,
    outline: Option<Outline>,
    steps: Option<Opened<StepsToast>>,
    heads_up: Option<Opened<HeadsUpCard>>,
    /// The ops of the latest drive, for the bar's text and Stop.
    last: Vec<Driving>,
    /// The drive's steps, for the step list.
    log: StepLog,
    hide: Option<Task<()>>,
    /// Until when the latest op reads as live, and the task that ends it.
    live_until: Option<Instant>,
    unhold: Option<Task<()>>,
    _watch: Task<()>,
    _esc: Task<()>,
    _enter: Subscription,
}

/// The driving windows automation can reach.
#[cfg(automation)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrivingWindow {
    HeadsUp,
    Bar,
    Outline,
    Steps,
}

impl DrivingIndicator {
    pub fn init(cx: &mut App) {
        let indicator = cx.new(|cx: &mut Context<Self>| {
            let changes = driving::watch();
            let watch = cx.spawn(async move |this, cx| {
                while changes.recv().await.is_ok() {
                    if this.update(cx, |this, cx| this.sync(cx)).is_err() {
                        return;
                    }
                }
            });
            let presses = driving::esc_presses();
            let esc = cx.spawn(async move |this, cx| {
                while presses.recv().await.is_ok() {
                    let stopped = this.update(cx, |this, cx| {
                        if this.bar.is_some() {
                            this.stop(cx);
                        }
                    });
                    if stopped.is_err() {
                        return;
                    }
                }
            });
            // Enter in dove's window while the heads-up shows is its Start
            // now (the card itself never takes the focus); the key goes no
            // further. Keys reach only the window with the focus.
            let this = cx.entity().downgrade();
            let enter = cx.intercept_keystrokes(move |event, window, cx| {
                let keystroke = &event.keystroke;
                if keystroke.key != "enter" || keystroke.modifiers.modified() {
                    return;
                }
                let Some(this) = this.upgrade() else { return };
                let indicator = this.read(cx);
                let Some(opened) = &indicator.heads_up else { return };
                if indicator.windows().iter().any(|ours| ours.window_id() == window.window_handle().window_id()) {
                    return;
                }
                driving::answer(opened.view.read(cx).request.id, driving::Answer::Start);
                cx.stop_propagation();
            });
            Self {
                bar: None,
                outline: None,
                steps: None,
                heads_up: None,
                last: Vec::new(),
                log: StepLog::default(),
                hide: None,
                live_until: None,
                unhold: None,
                _watch: watch,
                _esc: esc,
                _enter: enter,
            }
        });
        cx.set_global(GlobalIndicator(indicator));
        // Ops wait for the heads-up only where dove can show it.
        driving::set_host(platform::driving_supported());
        // Chords are sent as the keys of the layout in use (macOS).
        dove_os::desktop::read_keyboard_layout();
        cx.on_keyboard_layout_change(|_| dove_os::desktop::read_keyboard_layout()).detach();
        // The driving windows alone never keep dove running. GPUI runs
        // window-closed observers inside the update that closed the window,
        // which may be the indicator's own: read it once that update is over.
        cx.on_window_closed(|cx, _| {
            cx.defer(|cx| {
                let Some(indicator) = cx.try_global::<GlobalIndicator>().map(|global| global.0.clone()) else {
                    return;
                };
                let ours = indicator.read(cx).windows();
                if ours.is_empty() {
                    return;
                }
                let open = cx.windows();
                if open.iter().all(|window| ours.iter().any(|our| our.window_id() == window.window_id())) {
                    indicator.update(cx, |indicator, cx| indicator.close_all(cx));
                } else {
                    indicator.update(cx, |indicator, _| indicator.forget_closed(&open));
                }
            });
        })
        .detach();
    }

    /// The driving window automation asks for, while it is open.
    #[cfg(automation)]
    pub fn window(which: DrivingWindow, cx: &App) -> Option<AnyWindowHandle> {
        let indicator = cx.try_global::<GlobalIndicator>()?.0.read(cx);
        match which {
            DrivingWindow::HeadsUp => indicator.heads_up.as_ref().map(|opened| opened.handle),
            DrivingWindow::Bar => indicator.bar.as_ref().map(|(handle, _)| *handle),
            DrivingWindow::Outline => indicator.outline.as_ref().map(|outline| outline.window.handle),
            DrivingWindow::Steps => indicator.steps.as_ref().map(|opened| opened.handle),
        }
    }

    /// Every driving window open.
    fn windows(&self) -> Vec<AnyWindowHandle> {
        self.bar
            .iter()
            .map(|(handle, _)| *handle)
            .chain(self.outline.iter().map(|outline| outline.window.handle))
            .chain(self.steps.iter().map(|opened| opened.handle))
            .chain(self.heads_up.iter().map(|opened| opened.handle))
            .collect()
    }

    /// Drop the windows that were closed under us.
    fn forget_closed(&mut self, open: &[AnyWindowHandle]) {
        let gone = |handle: AnyWindowHandle| !open.iter().any(|window| window.window_id() == handle.window_id());
        if self.bar.as_ref().is_some_and(|(handle, _)| gone(*handle)) {
            self.bar = None;
            driving::esc_stops(false);
        }
        if self.outline.as_ref().is_some_and(|outline| gone(outline.window.handle)) {
            self.outline = None;
        }
        if self.steps.as_ref().is_some_and(|opened| gone(opened.handle)) {
            self.steps = None;
        }
        if self.heads_up.as_ref().is_some_and(|opened| gone(opened.handle)) {
            self.heads_up = None;
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        self.sync_heads_up(cx);
        let active = driving::active();
        if active.is_empty() {
            if self.bar.is_some() && self.hide.is_none() {
                self.hide = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINGER).await;
                    let _ = this.update(cx, |this, cx| {
                        this.hide = None;
                        if driving::active().is_empty() {
                            this.close(cx);
                        }
                    });
                }));
            }
            // A quick op (a click takes milliseconds) reads as live a moment.
            let left = self.live_until.map_or(Duration::ZERO, |until| until.saturating_duration_since(Instant::now()));
            if !left.is_zero() && self.bar.is_some() {
                self.unhold = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(left).await;
                    let _ = this.update(cx, |this, cx| {
                        this.unhold = None;
                        if driving::active().is_empty() {
                            this.show(false, cx);
                        }
                    });
                }));
            }
            self.show(!left.is_zero(), cx);
            return;
        }
        self.hide = None;
        self.unhold = None;
        self.live_until = Some(Instant::now() + HOLD);
        for op in &active {
            self.log.begin(&op_key(op), &op.step, &op.plan);
        }
        self.last = active;
        if self.bar.is_none() {
            self.open_bar(cx);
        }
        self.show(true, cx);
    }

    /// Show the oldest heads-up waiting, or none.
    fn sync_heads_up(&mut self, cx: &mut Context<Self>) {
        let first = driving::heads_ups().into_iter().next();
        let shown = self.heads_up.as_ref().map(|opened| opened.view.read(cx).request.id);
        if first.as_ref().map(|request| request.id) == shown {
            return;
        }
        if let Some(opened) = self.heads_up.take() {
            close_window(opened.handle, cx);
        }
        let Some(request) = first else {
            return;
        };
        // The step list would sit under the card.
        if let Some(opened) = self.steps.take() {
            close_window(opened.handle, cx);
        }
        let Some(screen) = place::screen(&platform::monitors()) else {
            // Nowhere to show it: the agent goes on as without one.
            driving::answer(request.id, driving::Answer::Start);
            return;
        };
        let rect = place::bottom_right(screen, (heads_up::WIDTH, heads_up::height(heads_up::items(&request).len())));
        let opened = open_popup(rect, screen.scale, "Dove: Flock wants to use your computer", false, cx, |_, cx| {
            HeadsUpCard::new(request.clone(), cx)
        });
        match opened {
            Some(opened) => self.heads_up = Some(opened),
            None => driving::answer(request.id, driving::Answer::Start),
        }
    }

    /// Tell the windows what is driven now (`live`) or was just now.
    fn show(&mut self, live: bool, cx: &mut Context<Self>) {
        let newest = self.last.last().cloned();
        let who = newest.as_ref().and_then(|op| who(&op.item_id, op.agent.as_deref(), cx));
        if let Some((_, bar)) = &self.bar {
            let last = self.last.clone();
            bar.update(cx, |bar, cx| {
                bar.driving = last;
                bar.live = live;
                cx.notify();
            });
        }
        self.sync_outline(live, who.as_ref(), cx);
        self.sync_steps(live, who, newest.as_ref(), cx);
    }

    /// The outline follows the heads-up's window while one shows, else the
    /// newest op's.
    fn sync_outline(&mut self, live: bool, who: Option<&Who>, cx: &mut Context<Self>) {
        let heads_up = self.heads_up.as_ref().map(|opened| opened.view.read(cx).request.clone());
        let want: Option<(Target, Mode, String)> = match heads_up {
            Some(request) => Some((request.target, Mode::HeadsUp, "Flock will use this window".into())),
            None if self.bar.is_some() => self.last.iter().rev().find_map(|op| {
                let name = who.map_or_else(|| "Flock".to_owned(), |who| who.name.to_string());
                let verb = if live { verb(op.op) } else { "driving" };
                op.target.clone().map(|target| (target, Mode::Driving, format!("Flock is {verb} · {name}")))
            }),
            None => None,
        };
        let Some((target, mode, label)) = want else {
            if let Some(outline) = self.outline.take() {
                close_window(outline.window.handle, cx);
            }
            return;
        };
        let frame = driving::window_frame(target.id).unwrap_or(target.bounds);
        if self.outline.as_ref().is_none_or(|outline| outline.target != target.id) {
            if let Some(outline) = self.outline.take() {
                close_window(outline.window.handle, cx);
            }
            self.open_outline(&target, frame, mode, cx);
        }
        // The latest pointer of this window's ops, also of one that already
        // ended (an element click takes milliseconds).
        let pointer = (mode == Mode::Driving)
            .then(driving::latest_pointer)
            .flatten()
            .filter(|op| op.target.as_ref().is_some_and(|t| t.id == target.id))
            .filter(|op| self.last.iter().any(|last| op_key(last) == op_key(op)))
            .and_then(|op| op.pointer.map(|pointer| (op_key(&op), pointer)));
        let Some(outline) = &mut self.outline else {
            return;
        };
        let scale = outline.scale;
        let new_op = pointer.as_ref().is_some_and(|(call, _)| outline.call.as_ref() != Some(call));
        if let Some((call, _)) = &pointer {
            outline.call = Some(call.clone());
        }
        let origin = (outline.frame.x, outline.frame.y);
        let name = who.map_or_else(|| SharedString::from("Flock"), |who| who.name.clone());
        outline.window.view.update(cx, |view, cx| {
            view.mode = mode;
            view.label = label.into();
            view.name = name;
            if new_op {
                view.new_op();
            }
            if let Some((_, pointer)) = pointer {
                let at = ((pointer.at.0 - origin.0) as f32 / scale, (pointer.at.1 - origin.1) as f32 / scale);
                view.point(at, pointer.clicks, cx);
            }
            cx.notify();
        });
    }

    fn open_outline(&mut self, target: &Target, frame: Frame, mode: Mode, cx: &mut Context<Self>) {
        let monitors = platform::monitors();
        let fallback = place::screen(&monitors).map_or(1., |screen| screen.scale);
        let physical = to_rect(frame);
        let scale = place::scale_at(physical, &monitors, fallback);
        let rect = place::around(physical, scale);
        let label_inside = label_inside(physical, &monitors, scale);
        let size = (frame.w as f32 / scale, frame.h as f32 / scale);
        let Some(window) = open_popup(rect, scale, "Dove: Flock's outline", true, cx, |_, _| {
            let mut view = DriveOverlay::new(mode, size);
            view.label_inside = label_inside;
            view
        }) else {
            return;
        };
        let id = target.id;
        // Follow the window while it moves or resizes (only while the
        // outline is open: it goes with it).
        let track = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TRACK).await;
                let moved = this.update(cx, |this, cx| this.track(id, cx));
                if moved.is_err() {
                    return;
                }
            }
        });
        self.outline = Some(Outline { window, target: id, frame, scale, call: None, _track: track });
    }

    /// The followed window's frame now: move the outline with it.
    fn track(&mut self, id: isize, cx: &mut Context<Self>) {
        let Some(outline) = &mut self.outline else {
            return;
        };
        let Some(frame) = driving::window_frame(id) else {
            return;
        };
        if outline.target != id || frame == outline.frame {
            return;
        }
        outline.frame = frame;
        let physical = to_rect(frame);
        let rect = place::around(physical, outline.scale);
        let size = (frame.w as f32 / outline.scale, frame.h as f32 / outline.scale);
        let monitors = platform::monitors();
        let inside = label_inside(physical, &monitors, outline.scale);
        outline.window.rect = rect;
        outline.window.view.update(cx, |view, cx| {
            view.frame = size;
            view.label_inside = inside;
            cx.notify();
        });
        if let Some(native) = outline.window.native {
            cx.spawn(async move |_, _| platform::set_rect(native, rect)).detach();
        }
    }

    fn sync_steps(&mut self, live: bool, who: Option<Who>, newest: Option<&Driving>, cx: &mut Context<Self>) {
        if self.bar.is_none() || self.heads_up.is_some() {
            if let Some(opened) = self.steps.take() {
                close_window(opened.handle, cx);
            }
            return;
        }
        let rows = self.log.rows(live);
        let app = newest
            .and_then(|op| op.target.as_ref())
            .map_or_else(|| "the clipboard".to_owned(), |target| app_name(&target.process));
        let Some(screen) = place::screen(&platform::monitors()) else {
            return;
        };
        let rect = place::bottom_right(screen, (steps::WIDTH, steps::height(rows.len())));
        match &mut self.steps {
            Some(opened) => {
                if opened.rect != rect {
                    opened.rect = rect;
                    if let Some(native) = opened.native {
                        cx.spawn(async move |_, _| platform::set_rect(native, rect)).detach();
                    }
                }
                opened.view.update(cx, |toast, cx| {
                    toast.rows = rows;
                    if who.is_some() {
                        toast.who = who;
                    }
                    toast.app = app;
                    cx.notify();
                });
            },
            None => {
                self.steps = open_popup(rect, screen.scale, "Dove: Flock's steps", false, cx, |_, _| StepsToast {
                    rows,
                    who,
                    app,
                });
            },
        }
    }

    fn open_bar(&mut self, cx: &mut Context<Self>) {
        let Some(screen) = place::screen(&platform::monitors()) else {
            return;
        };
        let rect = place::top_center(screen, (WIDTH, HEIGHT));
        if let Some(opened) = open_popup(rect, screen.scale, "Dove: an agent is driving input", false, cx, |_, _| DrivingBar {
            driving: Vec::new(),
            live: true,
        }) {
            self.bar = Some((opened.handle, opened.view));
            driving::esc_stops(place::esc_is_global());
        }
    }

    /// Show: flash the heads-up's outline.
    fn flash(&mut self, cx: &mut Context<Self>) {
        if let Some(outline) = &self.outline {
            outline.window.view.update(cx, |view, cx| view.flash(cx));
        }
    }

    /// The drive is over: close the bar, the outline (unless a heads-up
    /// shows it) and the step list.
    fn close(&mut self, cx: &mut Context<Self>) {
        self.hide = None;
        self.unhold = None;
        self.live_until = None;
        if let Some((handle, _)) = self.bar.take() {
            close_window(handle, cx);
            driving::esc_stops(false);
        }
        if let Some(opened) = self.steps.take() {
            close_window(opened.handle, cx);
        }
        if self.heads_up.is_none()
            && let Some(outline) = self.outline.take()
        {
            close_window(outline.window.handle, cx);
        }
        self.last.clear();
        self.log = StepLog::default();
    }

    /// dove is closing: every driving window goes.
    fn close_all(&mut self, cx: &mut Context<Self>) {
        self.close(cx);
        if let Some(opened) = self.heads_up.take() {
            close_window(opened.handle, cx);
        }
        if let Some(outline) = self.outline.take() {
            close_window(outline.window.handle, cx);
        }
    }

    /// Stop: fail every op in flight, stop the turn of each agent that
    /// drove (the session's own, or the worker's alone), close.
    fn stop(&mut self, cx: &mut Context<Self>) {
        driving::stop();
        let drivers = self.last.iter().filter_map(|op| who(&op.item_id, op.agent.as_deref(), cx));
        for (session, stop) in stops(drivers.map(|who| (who.session, who.worker))) {
            session.update(cx, |session, cx| match stop {
                Stop::Turn => session.cancel(cx),
                Stop::Worker(name) => {
                    session.command(Command::StopWorker { name, reason: driving::WORKER_STOPPED.to_owned() }, cx);
                },
            });
        }
        self.close(cx);
    }
}

/// What Stop stops in a session.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stop {
    /// The session's own turn (which also stops its workers).
    Turn,
    /// One worker's turn: the session's agent and its other workers go on.
    Worker(Arc<str>),
}

/// What Stop stops, per session, for the agents that drove: each `(session,
/// worker)` once, `None` being the session's own agent; stopping a
/// session's turn stops its workers too, so it takes their place.
fn stops<S: PartialEq>(drivers: impl IntoIterator<Item = (S, Option<Arc<str>>)>) -> Vec<(S, Stop)> {
    let mut out: Vec<(S, Stop)> = Vec::new();
    for (session, worker) in drivers {
        let stop = worker.map_or(Stop::Turn, Stop::Worker);
        if out.iter().any(|(known, known_stop)| *known == session && (*known_stop == Stop::Turn || *known_stop == stop)) {
            continue;
        }
        if stop == Stop::Turn {
            out.retain(|(known, _)| *known != session);
        }
        out.push((session, stop));
    }
    out
}

fn to_rect(frame: Frame) -> Rect {
    Rect::new(frame.x as f32, frame.y as f32, frame.w as f32, frame.h as f32)
}

/// Whether the outline's label must go inside it: above the window would
/// be past the top of its monitor.
fn label_inside(frame: Rect, monitors: &[crate::desktop_dock::snap::Monitor], scale: f32) -> bool {
    let center = frame.center();
    monitors
        .iter()
        .find(|monitor| monitor.bounds.contains(center))
        .is_some_and(|monitor| frame.y - place::PAD_TOP * scale < monitor.bounds.y)
}

/// `notepad.exe` → `Notepad`.
fn app_name(process: &str) -> String {
    let stem = process.strip_suffix(".exe").or_else(|| process.strip_suffix(".EXE")).unwrap_or(process);
    let mut chars = stem.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// Close `handle` once the current update is over: Stop runs inside the
/// bar's own window update, where the window can't be reached (it would
/// stay open), and closing it runs window-closed observers right there.
fn close_window(handle: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    });
}

/// Open a driving window at `rect` (physical pixels): hidden at first,
/// then moved there, kept above other windows and shown without
/// activation; never activated by a click, and with `input_transparent`
/// taking no input at all.
fn open_popup<V: Render>(
    rect: Rect,
    scale: f32,
    title: &str,
    input_transparent: bool,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
) -> Option<Opened<V>> {
    let bounds = Bounds::new(point(px(rect.x / scale), px(rect.y / scale)), size(px(rect.w / scale), px(rect.h / scale)));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        // Shown without activation: the driven window keeps the focus.
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("dove".into()),
        // Never the active window: keep its motion smooth.
        inactive_frame_interval: None,
        ..WindowOptions::default()
    };
    let mut native = None;
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        window.set_window_title(title);
        native = platform::native(window);
        cx.new(|cx| build(window, cx))
    });
    let (handle, view) = match opened {
        Ok(opened) => opened,
        Err(err) => {
            log::warn!("driving: could not open {title:?}: {err:#}");
            return None;
        },
    };
    // The component layer paints the theme's window colour (the panel's,
    // 88% opaque) under the content: over the driven window that was a
    // dark veil, and dark squares at the cards' round corners.
    let _ = handle.update(cx, |_, window, cx| crate::desktop_dock::transparent_root(window, cx));
    cx.spawn(async move |_| {
        if let Some(native) = native {
            // Clicks on the outline reach the window under it, in any app;
            // the others never take the focus from the driven window.
            if input_transparent {
                platform::input_transparent(native);
            } else {
                platform::never_activate(native);
            }
            platform::clear_backdrop(native);
            platform::set_rect(native, rect);
            platform::set_topmost(native, true);
            platform::show(native, true);
        }
    })
    .detach();
    Some(Opened { handle, view, native, rect })
}

/// The bar itself.
pub struct DrivingBar {
    driving: Vec<Driving>,
    /// An op is running now (else the last one just ended).
    live: bool,
}

/// One beat of the bar's dot.
const PULSE: Duration = Duration::from_millis(1400);

impl Render for DrivingBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let stop = h_flex()
            .id("driving-stop")
            .flex_none()
            .h(px(28.))
            .px(px(12.))
            .gap(px(6.))
            .rounded(px(8.))
            .bg(t.primary)
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.on_primary)
            .cursor_pointer()
            .hover(|style| style.opacity(0.9))
            .child(div().size(px(9.)).rounded(px(2.)).bg(t.on_primary))
            .child("Stop")
            .on_click(|_, _, cx| {
                if let Some(indicator) = cx.try_global::<GlobalIndicator>().map(|global| global.0.clone()) {
                    indicator.update(cx, |indicator, cx| indicator.stop(cx));
                }
            });
        let pulse = motion::duration(PULSE, cx);
        let dot = div()
            .relative()
            .flex_none()
            .size(px(12.))
            .rounded_full()
            .border_2()
            .border_color(t.accent.opacity(0.35))
            .child(div().absolute().top(px(1.)).left(px(1.)).size(px(6.)).rounded_full().bg(t.accent))
            .when(self.live && !pulse.is_zero(), |dot| {
                let ring = t.accent;
                dot.child(
                    div().absolute().inset_0().rounded_full().border_1().border_color(ring).with_animation(
                        "driving-pulse",
                        Animation::new(pulse).repeat(),
                        move |halo, p| {
                            let grow = 6. * p;
                            halo.top(px(-grow - 2.))
                                .left(px(-grow - 2.))
                                .size(px(12. + 2. * grow))
                                .border_color(ring.opacity(0.6 * (1. - p)))
                        },
                    ),
                )
            });
        let (phrase, window) = caption(&self.driving, self.live);
        let text = h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(5.))
            .text_size(px(13.5))
            .whitespace_nowrap()
            .child(div().flex_none().text_color(t.text_secondary).child(phrase))
            .children(window.map(|window| {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(window)
            }));
        let hint = h_flex()
            .flex_none()
            .gap(px(6.))
            .child(crate::chrome::quick_fix::kbd(&t).child("Esc"))
            .child(div().text_size(px(12.5)).text_color(t.text_muted).child("to stop"));
        h_flex()
            .size_full()
            .pl(px(14.))
            .pr(px(8.))
            .gap(px(12.))
            .rounded(px(12.))
            .bg(Hsla { a: 1., ..t.panel_bg })
            .border_1()
            .border_color(t.border_strong)
            .child(dot)
            .child(text)
            .child(hint)
            .child(stop)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn op(op: &'static str, window: &str) -> Driving {
        let clipboard = op.starts_with("clipboard");
        Driving {
            item_id: "c".into(),
            agent: None,
            op,
            window: window.into(),
            target: (!clipboard).then(|| Target { id: 1, process: "notepad.exe".into(), bounds: Frame::default() }),
            step: String::new(),
            plan: Vec::new(),
            pointer: None,
        }
    }

    #[test]
    fn the_caption_says_what_the_newest_op_does_and_where() {
        let caption = |ops: &[Driving], live| {
            let (phrase, window) = super::caption(ops, live);
            (phrase, window.unwrap_or_default())
        };
        assert_eq!(caption(&[], true), ("An agent is driving input".into(), String::new()));
        assert_eq!(caption(&[op("type", "notes.txt - Notepad")], true), ("Flock is typing in".into(), "notes.txt - Notepad".into()));
        assert_eq!(caption(&[op("type", "A"), op("click", "B")], true), ("Flock is clicking in".into(), "B".into()));
        assert_eq!(caption(&[op("key", "B")], true), ("Flock is pressing keys in".into(), "B".into()));
        assert_eq!(caption(&[op("clipboard_set", "the clipboard")], true), ("Flock is setting the clipboard".into(), String::new()));
        assert_eq!(caption(&[op("key", "B")], false), ("Flock is driving".into(), "B".into()));
        assert_eq!(caption(&[op("focus", "C")], true), ("Flock is focusing".into(), "C".into()));
    }

    #[test]
    fn labels_and_names_read_as_the_design_has_them() {
        assert_eq!(verb("type"), "typing");
        assert_eq!(verb("scroll"), "scrolling");
        assert_eq!(verb("key"), "pressing keys");
        assert_eq!(app_name("notepad.exe"), "Notepad");
        assert_eq!(app_name("CalculatorApp.EXE"), "CalculatorApp");
        assert_eq!(short("  \nsave a hello note\nmore"), "save a hello note");
        assert_eq!(short(&"x".repeat(60)), format!("{}…", "x".repeat(47)));
    }

    #[test]
    fn stop_stops_the_turn_of_whichever_agent_drove() {
        let worker = |name: &str| Some(Arc::<str>::from(name));
        // The lead drove: its session's turn.
        assert_eq!(stops([(1, None)]), [(1, Stop::Turn)]);
        // A worker drove: that worker alone, once however many ops it made.
        assert_eq!(stops([(1, worker("Worker")), (1, worker("Worker"))]), [(1, Stop::Worker("Worker".into()))]);
        // Two workers of one session, and one of another.
        assert_eq!(
            stops([(1, worker("A")), (1, worker("B")), (2, worker("A"))]),
            [(1, Stop::Worker("A".into())), (1, Stop::Worker("B".into())), (2, Stop::Worker("A".into()))]
        );
        // The lead's turn stops its workers too: it takes their place.
        assert_eq!(stops([(1, worker("A")), (2, worker("B")), (1, None), (1, worker("C"))]), [
            (2, Stop::Worker("B".into())),
            (1, Stop::Turn)
        ]);
        assert_eq!(stops(Vec::<(u8, Option<Arc<str>>)>::new()), []);
    }

    #[test]
    fn the_label_goes_inside_at_the_top_of_a_monitor() {
        let monitor = crate::desktop_dock::snap::Monitor {
            id: "m".into(),
            bounds: Rect::new(0., 0., 1920., 1080.),
            work: Rect::new(0., 0., 1920., 1040.),
            scale: 1.,
            primary: true,
        };
        assert!(label_inside(Rect::new(0., 0., 1920., 1040.), std::slice::from_ref(&monitor), 1.), "maximized");
        assert!(!label_inside(Rect::new(200., 150., 800., 600.), std::slice::from_ref(&monitor), 1.));
        assert!(!label_inside(Rect::new(200., 26000., 400., 300.), std::slice::from_ref(&monitor), 1.), "off every monitor");
    }

    /// dove's theme (the bar draws with it) and the indicator.
    fn init(cx: &mut App) {
        gpui_kit::init(cx);
        crate::theme::init(crate::theme::ThemeId::ALL[0], cx);
        DrivingIndicator::init(cx);
    }

    /// A bar window to hand the indicator, as `open_bar` would.
    fn open_bar(indicator: &Entity<DrivingIndicator>, cx: &mut App) -> WindowHandle<DrivingBar> {
        let handle =
            cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| DrivingBar { driving: Vec::new(), live: true }));
        let handle = handle.expect("the test platform opens windows");
        let bar = handle.entity(cx).expect("the bar's view");
        indicator.update(cx, |indicator, _| indicator.bar = Some((handle.into(), bar)));
        handle
    }

    fn indicator(cx: &App) -> Entity<DrivingIndicator> {
        cx.global::<GlobalIndicator>().0.clone()
    }

    /// The linger timer closes the bar inside `indicator.update`; the
    /// window-closed observer, which GPUI runs inside that update, used to read
    /// the indicator there and panic ("cannot read dove::driving::DrivingIndicator
    /// while it is already being updated"), which aborted dove.
    #[test]
    fn closing_the_bar_from_the_indicator_does_not_read_it_mid_update() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            init(cx);
            let indicator = indicator(cx);
            open_bar(&indicator, cx);
            indicator.update(cx, |indicator, cx| indicator.close(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(indicator(cx).read(cx).bar.is_none()));
        assert!(cx.windows().is_empty(), "the bar's window is closed");
    }

    /// Stop closes the bar from its own click, inside the bar window's update.
    #[test]
    fn stop_closes_the_bar_from_inside_its_window() {
        let cx = gpui_test::TestAppContext::single();
        let bar = cx.update(|cx| {
            init(cx);
            open_bar(&indicator(cx), cx)
        });
        cx.update(|cx| {
            bar.update(cx, |_, _, cx| indicator(cx).update(cx, |indicator, cx| indicator.close(cx))).unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(indicator(cx).read(cx).bar.is_none()));
        assert!(cx.windows().is_empty(), "the bar's window is closed");
    }

    /// dove's last window closing closes the bar too, from the observer.
    #[test]
    fn the_bar_closes_with_the_last_window() {
        let cx = gpui_test::TestAppContext::single();
        let main = cx.update(|cx| {
            init(cx);
            let main = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty)).unwrap();
            open_bar(&indicator(cx), cx);
            main
        });
        assert_eq!(cx.windows().len(), 2);
        cx.update(|cx| main.update(cx, |_, window, _| window.remove_window()).unwrap());
        cx.run_until_parked();
        cx.update(|cx| assert!(indicator(cx).read(cx).bar.is_none()));
        assert!(cx.windows().is_empty(), "the bar went with the last window");
    }

    /// The window colour the component layer paints under every window's
    /// content stays off the driving windows: they float over other apps.
    #[test]
    fn the_driving_windows_are_clear_but_for_their_content() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            init(cx);
            let opened = open_popup(Rect::new(0., 0., 400., 200.), 1., "Dove: test", true, cx, |_, _| DrivingBar {
                driving: Vec::new(),
                live: true,
            })
            .expect("the test platform opens windows");
            let clear: Fill = transparent_black().into();
            opened
                .handle
                .update(cx, |_, window, cx| {
                    let root = window.root::<gpui_kit::base::Root>().flatten().expect("gpui-kit's root");
                    root.update(cx, |root, _| assert_eq!(root.style().background.as_ref(), Some(&clear)));
                })
                .unwrap();
        });
    }
}
