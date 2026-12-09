//! The browser live view: while an agent's `browser` session runs, a
//! floating window over the panes shows its page live (the tool's
//! screencast, redrawn only when a frame arrives), the element each op acts
//! on outlined with its ref, the pointer and a ripple where it clicks, and
//! a caption of what it does, its step, the value it last read, its
//! progress and the page's console and network tallies (the design:
//! `design/agent-tools/live-browser*.png`).
//!
//! The user can pause the agent's next op, take the browser over (the
//! session relaunches headed on the same profile and page; the agent waits
//! until Hand back) and stop it. The window drags by its header, resizes
//! from its corner (the place is remembered), maximizes over the panes,
//! collapses to a chip (its LIVE pill), and hides with ×; Ctrl K "Show the
//! agents' browser" ([`ShowBrowser`]) brings it back. It closes when the
//! session ends; several sessions stack. Once its task's turn is over it
//! says Ended with the last page, without Pause, Stop or Take over: a task
//! that waits for you (Idle, interrupted) folds it to a chip docked at the
//! bottom right (one per project), a finished one (Done, failed, closed)
//! hides it (Show browser brings it back). Put away so, it stays so (over
//! project switches too) until the agent uses the browser again.
//!
//! Sessions come from `dove_agent::tools::browser::live` through
//! [`watch`], which [`crate::tool_watch::watch`] hands to every Flock
//! session; [`overlay`] is drawn by the shown workspace, over its own
//! project's tasks only, each window naming its project and task.

mod model;

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::tools::browser::live::{BrowserWatch, Hold, LiveControl, LiveEvent, LiveFeed, display_url};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    motion,
    settings::Settings,
    theme::{Tokens, tokens},
};
use model::{Dot, LiveModel};

actions!(
    dove,
    [
        /// Bring back the live browser windows hidden with ×.
        ShowBrowser,
    ]
);

/// The window's size at first: the page area at the screencast's 16:10.
const WIDTH: f32 = 540.;
const HEIGHT: f32 = 436.;
const MIN_WIDTH: f32 = 380.;
const MIN_HEIGHT: f32 = 280.;
const HEADER: f32 = 40.;
const CAPTION: f32 = 60.;
/// Around the page.
const PAD: f32 = 8.;
/// From the area's edges, at first and when maximized.
const MARGIN: f32 = 12.;
/// Each further session's window, down and left of the one before.
const STACK: f32 = 28.;
/// What stays on screen of a window dragged off an edge.
const KEEP: f32 = 80.;
const RIPPLE: Duration = Duration::from_millis(450);
/// The pointer's tip in its 20 px glyph (Lucide's mouse-pointer-2).
const POINTER: f32 = 20.;
const POINTER_TIP: f32 = 3.6;

/// Where a window sits in the area over the panes: from the area's right
/// and top edges, and its size. Kept in settings (`browser_view`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub right: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for Place {
    fn default() -> Self {
        Self { right: MARGIN, top: MARGIN, width: WIDTH, height: HEIGHT }
    }
}

impl Place {
    /// Kept usable in an area of `area` (logical px): at least its minimum
    /// size, no larger than the area, and [`KEEP`] px of it on screen.
    fn clamped(self, area: Size<Pixels>) -> Self {
        let (area_w, area_h) = (f32::from(area.width), f32::from(area.height));
        if area_w <= 0. || area_h <= 0. {
            return self;
        }
        let width = self.width.max(MIN_WIDTH).min(area_w.max(MIN_WIDTH));
        let height = self.height.max(MIN_HEIGHT).min(area_h.max(MIN_HEIGHT));
        let right = self.right.clamp(KEEP - width, (area_w - KEEP).max(KEEP - width));
        let top = self.top.clamp(0., (area_h - HEADER).max(0.));
        Self { right, top, width, height }
    }
}

struct LiveGlobal {
    feeds: smol::channel::Sender<(LiveFeed, Owner)>,
    views: Vec<Entity<LiveView>>,
    /// The area over the panes, as last painted.
    area: Rc<Cell<Bounds<Pixels>>>,
}

impl Global for LiveGlobal {}

fn global(cx: &mut App) -> &mut LiveGlobal {
    if !cx.has_global::<LiveGlobal>() {
        let (feeds, started) = smol::channel::unbounded::<(LiveFeed, Owner)>();
        cx.spawn(async move |cx| {
            while let Ok((feed, owner)) = started.recv().await {
                cx.update(|cx| add(feed, owner, cx));
            }
        })
        .detach();
        cx.set_global(LiveGlobal { feeds, views: Vec::new(), area: Rc::default() });
    }
    cx.global_mut::<LiveGlobal>()
}

/// The task whose browser sessions a [`watch`] reports: the window of the
/// project it works in shows them, under its name.
#[derive(Clone, Debug)]
pub struct Owner {
    /// The task's session (its title is read when drawn).
    pub session: EntityId,
    /// The folder the task works in.
    pub cwd: PathBuf,
}

/// What a Flock session (the task `owner`) reports its browser sessions to.
pub fn watch(owner: Owner, cx: &mut App) -> Arc<dyn BrowserWatch> {
    Arc::new(Watcher(global(cx).feeds.clone(), owner))
}

struct Watcher(smol::channel::Sender<(LiveFeed, Owner)>, Owner);

impl BrowserWatch for Watcher {
    fn started(&self, feed: LiveFeed) {
        let _ = self.0.send_blocking((feed, self.1.clone()));
    }
}

/// Whether the window of the project at `root` shows a browser of the task
/// working in `cwd`: its own project's tasks (in it or its task worktrees).
fn shown_in(root: &Path, cwd: &Path) -> bool {
    crate::tasks::in_project(root)(cwd)
}

/// Where a browser's task is, for its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The task runs, or the user has the browser (taken over, the agent
    /// waits on them).
    Live,
    /// Its turn is over and it waits for you (Idle, interrupted).
    Resting,
    /// Finished: Done, failed, closed, or gone.
    Over,
}

/// The phase of a browser whose task is at `status` (`None`: the task is
/// gone); `taken`: the user has the browser.
fn phase_of(status: Option<&dove_agents::Status>, taken: bool) -> Phase {
    use dove_agents::Status;
    match status {
        _ if taken => Phase::Live,
        Some(status) if crate::agents::is_running(status) => Phase::Live,
        Some(Status::Idle | Status::Interrupted) => Phase::Resting,
        _ => Phase::Over,
    }
}

/// How a window is put away when its task moves from `was` to `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Away {
    /// Folded to its docked chip.
    Chip,
    /// Hidden; Show browser brings it back.
    Hidden,
}

fn put_away_as(was: Phase, now: Phase) -> Option<Away> {
    match (was, now) {
        (Phase::Live, Phase::Resting) => Some(Away::Chip),
        (Phase::Live | Phase::Resting, Phase::Over) => Some(Away::Hidden),
        _ => None,
    }
}

/// Of the windows shown (`ended_chips[i]`: window `i` is an ended task's
/// chip), the ones drawn: every other window and the newest ended chip, so
/// ended chips don't pile up.
fn drawn(ended_chips: &[bool]) -> Vec<bool> {
    let newest = ended_chips.iter().rposition(|chip| *chip);
    ended_chips.iter().enumerate().map(|(ix, chip)| !chip || Some(ix) == newest).collect()
}

/// A window put away after its turn comes back when the agent uses the
/// browser again (an op is queued or starts), not for frames or tallies.
fn wakes(put_away: bool, event: &LiveEvent) -> bool {
    put_away && matches!(event, LiveEvent::Queued { .. } | LiveEvent::Step(_))
}

/// The window's name: `minecraft-clone · Build the game · Flock’s browser`.
fn heading(cwd: &Path, task: Option<&str>, who: &str) -> String {
    let project = crate::spending::project_name(&cwd.to_string_lossy());
    match task {
        Some(task) => format!("{project} · {task} · {who}’s browser"),
        None => format!("{project} · {who}’s browser"),
    }
}

fn add(feed: LiveFeed, owner: Owner, cx: &mut App) {
    let views = global(cx).views.clone();
    let stacked = views.iter().filter(|view| !view.read(cx).hidden && view.read(cx).owner.cwd == owner.cwd).count();
    let view = cx.new(|cx| LiveView::new(feed, owner, stacked, cx));
    global(cx).views.push(view);
    cx.refresh_windows();
}

fn remove(id: u64, cx: &mut App) {
    global(cx).views.retain(|view| view.entity_id().as_u64() != id);
    cx.refresh_windows();
}

/// Bring back every live window of the project at `root` hidden with ×
/// (Ctrl K "Show the agents' browser"); a notice when none of its agents
/// is using a browser.
pub fn show_all(root: &Path, window: &mut Window, cx: &mut App) {
    let views: Vec<Entity<LiveView>> = cx
        .try_global::<LiveGlobal>()
        .map(|global| global.views.iter().filter(|view| shown_in(root, &view.read(cx).owner.cwd)).cloned().collect())
        .unwrap_or_default();
    if views.is_empty() {
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Info, "No agent is using a browser right now.");
        return;
    }
    for view in views {
        view.update(cx, |view, cx| view.show(cx));
    }
    cx.refresh_windows();
}

/// The live windows over the shown workspace, of its project at `root`'s
/// tasks: the area between `top` and `bottom` (window px) they move in.
pub fn overlay(root: &Path, top: Pixels, bottom: Pixels, cx: &App) -> Option<AnyElement> {
    let global = cx.try_global::<LiveGlobal>()?;
    let shown: Vec<Entity<LiveView>> = global
        .views
        .iter()
        .filter(|view| {
            let view = view.read(cx);
            !view.hidden && shown_in(root, &view.owner.cwd)
        })
        .cloned()
        .collect();
    let chips: Vec<bool> = shown
        .iter()
        .map(|view| {
            let view = view.read(cx);
            view.collapsed && view.turn_ended(view.control.hold(), cx)
        })
        .collect();
    let shown: Vec<Entity<LiveView>> = shown.into_iter().zip(drawn(&chips)).filter_map(|(view, drawn)| drawn.then_some(view)).collect();
    if shown.is_empty() {
        return None;
    }
    let area = global.area.clone();
    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .top(top)
            .bottom(bottom)
            .child(canvas(move |bounds, _, _| area.set(bounds), |_, _, _, _| {}).absolute().size_full())
            .on_drag_move::<MoveLive>(|event, _, cx| {
                let view = event.drag(cx).0.clone();
                let (position, bounds) = (event.event.position, event.bounds);
                view.update(cx, |view, cx| view.drag_to(position, bounds, cx));
            })
            .on_drag_move::<ResizeLive>(|event, _, cx| {
                let view = event.drag(cx).0.clone();
                let (position, bounds) = (event.event.position, event.bounds);
                view.update(cx, |view, cx| view.resize_to(position, bounds, cx));
            })
            .on_drop::<MoveLive>(|drag, _, cx| drag.0.update(cx, |view, _| view.remember()))
            .on_drop::<ResizeLive>(|drag, _, cx| drag.0.update(cx, |view, _| view.remember()))
            .children(shown)
            .into_any_element(),
    )
}

/// Dragging a window by its header.
#[derive(Clone)]
struct MoveLive(Entity<LiveView>);

/// Dragging a window's corner.
#[derive(Clone)]
struct ResizeLive(Entity<LiveView>);

/// What follows the pointer while dragging: nothing (the window moves).
struct NoGhost;

impl Render for NoGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// One session's window.
pub struct LiveView {
    agent: Option<String>,
    owner: Owner,
    control: Arc<LiveControl>,
    model: LiveModel,
    /// The page as last decoded, and the frame waiting to be.
    frame: Option<Arc<RenderImage>>,
    pending: Option<Arc<[u8]>>,
    decoding: Option<Task<()>>,
    place: Place,
    hidden: bool,
    collapsed: bool,
    maximized: bool,
    /// Stop was pressed; the session is closing.
    stopping: bool,
    /// The task's phase when last looked at.
    was: Phase,
    /// Folded or hidden while (or because) the turn was over: the agent's
    /// next op on this browser brings the window back.
    put_away: bool,
    /// Follows the task's status (its turn ends).
    _owner: Vec<Subscription>,
    /// Where the header was grabbed, from the window's corner.
    grab: Point<Pixels>,
    /// Redraws when the outline's hold ends.
    hold: Option<Task<()>>,
    _feed: Task<()>,
}

impl LiveView {
    fn new(feed: LiveFeed, owner: Owner, stacked: usize, cx: &mut Context<Self>) -> Self {
        let LiveFeed { agent, events, control, .. } = feed;
        control.set_shown(true);
        let feed = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let mut batch = vec![event];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                if this.update(cx, |view, cx| view.take(batch, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |view, cx| view.ended(cx));
        });
        let remembered = Settings::load().browser_view.unwrap_or_default();
        let offset = STACK * stacked as f32;
        let place = Place { right: remembered.right + offset, top: remembered.top + offset, ..remembered };
        let owned = crate::agents::AgentStore::read_global(cx).sessions().iter().find(|session| session.entity_id() == owner.session).cloned();
        let _owner = owned
            .map(|session| vec![cx.observe(&session, |view, _, cx| view.follow_turn(cx)), cx.observe_release(&session, |view, _, cx| view.follow_turn(cx))])
            .unwrap_or_default();
        cx.on_release(|view: &mut Self, cx| {
            view.control.set_shown(false);
            if let Some(frame) = view.frame.take() {
                cx.defer(move |cx| cx.drop_image(frame, None));
            }
        })
        .detach();
        Self {
            agent,
            owner,
            control,
            model: LiveModel::default(),
            frame: None,
            pending: None,
            decoding: None,
            place,
            hidden: false,
            collapsed: false,
            maximized: false,
            stopping: false,
            was: Phase::Live,
            put_away: false,
            _owner,
            grab: Point::default(),
            hold: None,
            _feed: feed,
        }
    }

    /// `minecraft-clone · Build the game · Flock’s browser`: whose project,
    /// task and agent (Take over, Pause and Stop act on this one).
    fn title(&self, cx: &App) -> String {
        let task = self.owner_session(cx).map(|session| session.read(cx).title());
        heading(&self.owner.cwd, task.as_deref(), self.who())
    }

    fn owner_session<'a>(&self, cx: &'a App) -> Option<&'a Entity<crate::agents::AgentSession>> {
        crate::agents::AgentStore::read_global(cx).sessions().iter().find(|session| session.entity_id() == self.owner.session)
    }

    /// Its task's turn is over: the window says Ended, with no controls.
    fn turn_ended(&self, hold: Hold, cx: &App) -> bool {
        self.phase(hold, cx) != Phase::Live
    }

    fn phase(&self, hold: Hold, cx: &App) -> Phase {
        let status = self.owner_session(cx).map(|session| session.read(cx).status());
        phase_of(status, self.model.taken_over || hold.want_taken)
    }

    /// The task's status changed: once its turn is over the window gets
    /// out of the way of the board (its chip, or hidden once finished).
    fn follow_turn(&mut self, cx: &mut Context<Self>) {
        let now = self.phase(self.control.hold(), cx);
        match put_away_as(self.was, now) {
            Some(Away::Chip) => {
                self.collapsed = true;
                self.put_away = true;
                cx.defer(|cx| cx.refresh_windows());
            }
            Some(Away::Hidden) => self.hide(cx),
            None => {}
        }
        self.was = now;
        cx.notify();
    }

    fn who(&self) -> &str {
        self.agent.as_deref().unwrap_or("Flock")
    }

    fn take(&mut self, batch: Vec<LiveEvent>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = false;
        for event in batch {
            if let LiveEvent::Frame { jpeg, .. } = &event {
                self.pending = Some(jpeg.clone());
            }
            if wakes(self.put_away, &event) {
                self.show(cx);
            }
            changed |= self.model.apply(event, now);
        }
        self.decode(cx);
        self.hold = self.model.aim_ends().map(|ends| {
            let wait = ends.saturating_duration_since(now);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
        if changed && !self.hidden {
            cx.notify();
        }
    }

    /// Decode the newest frame waiting (one at a time; skipped frames are
    /// never decoded, nor any while the window is hidden).
    fn decode(&mut self, cx: &mut Context<Self>) {
        if self.decoding.is_some() || self.hidden {
            return;
        }
        let Some(jpeg) = self.pending.take() else { return };
        self.decoding = Some(cx.spawn(async move |this, cx| {
            let image = cx.background_spawn(async move { decode_jpeg(&jpeg) }).await;
            let _ = this.update(cx, |view, cx| {
                view.decoding = None;
                if let Some(image) = image {
                    if let Some(old) = view.frame.replace(image) {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                }
                view.decode(cx);
            });
        }));
    }

    fn ended(&mut self, cx: &mut Context<Self>) {
        let id = cx.entity_id().as_u64();
        cx.defer(move |cx| remove(id, cx));
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        self.hidden = false;
        self.collapsed = false;
        self.put_away = false;
        self.control.set_shown(true);
        self.decode(cx);
        cx.notify();
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        self.hidden = true;
        self.put_away |= self.turn_ended(self.control.hold(), cx);
        self.control.set_shown(false);
        cx.notify();
        cx.defer(|cx| cx.refresh_windows());
    }

    fn drag_to(&mut self, position: Point<Pixels>, area: Bounds<Pixels>, cx: &mut Context<Self>) {
        let left = f32::from(position.x - area.origin.x - self.grab.x);
        let top = f32::from(position.y - area.origin.y - self.grab.y);
        let width = self.size().0;
        self.place = Place { right: f32::from(area.size.width) - left - width, top, ..self.place }.clamped(area.size);
        cx.notify();
    }

    fn resize_to(&mut self, position: Point<Pixels>, area: Bounds<Pixels>, cx: &mut Context<Self>) {
        let area_w = f32::from(area.size.width);
        let left = area_w - self.place.right - self.place.width;
        let width = (f32::from(position.x - area.origin.x) - left).max(MIN_WIDTH);
        let height = (f32::from(position.y - area.origin.y) - self.place.top).max(MIN_HEIGHT);
        self.place = Place { right: area_w - left - width, width, height, ..self.place };
        cx.notify();
    }

    /// Keep the place for the next session's window.
    fn remember(&self) {
        let mut settings = Settings::load();
        settings.browser_view = Some(self.place);
        if let Err(err) = settings.save() {
            log::warn!("browser live view: could not save its place: {err:#}");
        }
    }

    /// The window's size now (logical px).
    fn size(&self) -> (f32, f32) {
        (self.place.width, self.place.height)
    }

    fn render_header(&self, hold: Hold, ended: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let entity = cx.entity();
        // The tip is read when drawn, so it follows a state change under it.
        let icon_button = |id: &'static str, icon: IconName, tip: Rc<dyn Fn(&App) -> &'static str>| {
            let hover = t.hover_bg;
            div()
                .id(id)
                .flex_none()
                .size(px(26.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip(move |window, cx| {
                    let tip = tip.clone();
                    Tooltip::element(move |_, cx| tip(cx)).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary))
        };
        let (pill_label, pill_color) = if ended {
            ("ENDED", t.text_muted)
        } else if hold.paused {
            ("PAUSED", t.warning)
        } else {
            ("LIVE", t.accent)
        };
        let pill = h_flex()
            .id("browser-live-pill")
            .flex_none()
            .h(px(20.))
            .px(px(8.))
            .gap(px(5.))
            .rounded_full()
            .bg(pill_color.opacity(0.17))
            .cursor_pointer()
            .tooltip(|window, cx| Tooltip::new("Collapse to a chip").build(window, cx))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.collapsed = true;
                view.put_away |= view.turn_ended(view.control.hold(), cx);
                cx.notify();
            }))
            .child(div().size(px(6.)).rounded_full().bg(pill_color))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pill_color)
                    .child(pill_label),
            );
        let url = display_url(&self.model.url);
        let secure = self.model.url.starts_with("https://")
            || ["localhost", "127.", "[::1]"].iter().any(|local| url.starts_with(local));
        let reload_hover = t.text;
        let address = h_flex()
            .flex_1()
            .min_w_0()
            .h(px(26.))
            .px(px(10.))
            .gap(px(7.))
            .rounded(px(8.))
            .bg(t.pill_bg)
            .child(Icon::new(if secure { IconName::Lock } else { IconName::Globe }).size(px(13.)).text_color(t.text_muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(url),
            )
            .when(!ended, |address| {
                address.child(
                    div()
                        .id("browser-live-reload")
                        .flex_none()
                        .cursor_pointer()
                        .text_color(t.text_muted)
                        .hover(move |style| style.text_color(reload_hover))
                        .tooltip(|window, cx| Tooltip::new("Reload the page").build(window, cx))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|view, _: &ClickEvent, _, _| view.control.reload()))
                        .child(Icon::new(IconName::RotateCw).size(px(13.))),
                    )
            });
        let taking = hold.want_taken;
        let take_hover = t.hover_bg;
        let take = h_flex()
            .id("browser-live-take")
            .flex_none()
            .h(px(26.))
            .px(px(8.))
            .gap(px(5.))
            .rounded(px(8.))
            .border_1()
            .border_color(if taking { t.accent_border } else { t.border_strong })
            .when(taking, |this| this.bg(t.accent_tint))
            .cursor_pointer()
            .hover(move |style| style.bg(take_hover))
            .tooltip({
                // Read when drawn: the text follows Take over ⇄ Hand back
                // while it shows.
                let control = self.control.clone();
                move |window, cx| {
                    let control = control.clone();
                    Tooltip::element(move |_, _| {
                        if control.hold().want_taken {
                            "Give the browser back to the agent (headless again)"
                        } else {
                            "Open this browser in a window you drive; the agent waits"
                        }
                    })
                    .build(window, cx)
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                if view.control.hold().want_taken {
                    view.control.hand_back();
                } else {
                    view.control.take_over();
                }
                cx.notify();
            }))
            .child(Icon::new(if taking { IconName::Undo2 } else { IconName::Hand }).size(px(13.)).text_color(t.text))
            .child(div().text_size(px(12.5)).text_color(t.text).child(if taking { "Hand back" } else { "Take over" }));
        let maximized = self.maximized;
        h_flex()
            .id("browser-live-header")
            .flex_none()
            .h(px(HEADER))
            .pl(px(12.))
            .pr(px(8.))
            .gap(px(10.))
            .border_b_1()
            .border_color(t.border)
            .when(!maximized, |this| {
                this.cursor_grab().on_drag(MoveLive(entity.clone()), |drag, offset, _, cx| {
                    drag.0.update(cx, |view, _| view.grab = offset);
                    cx.new(|_| NoGhost)
                })
            })
            .child(pill)
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(self.title(cx)),
            )
            .child(address)
            .when(!ended, |header| header.child(take))
            // Maximize and close side by side, as in the design.
            .child(
                h_flex()
                    .flex_none()
                    .child(
                        icon_button("browser-live-maximize", if maximized { IconName::Minimize2 } else { IconName::Maximize2 }, {
                            let view = entity.downgrade();
                            Rc::new(move |cx: &App| {
                                if view.upgrade().is_some_and(|view| view.read(cx).maximized) {
                                    "Restore"
                                } else {
                                    "Maximize over the panes"
                                }
                            })
                        })
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.maximized = !view.maximized;
                            cx.notify();
                        })),
                    )
                    .child(
                        icon_button("browser-live-close", IconName::X, Rc::new(|_: &App| "Hide (the browser keeps running)"))
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.hide(cx))),
                    ),
            )
            .into_any_element()
    }

    /// The page, fitted into `area` (logical px), and the element the op
    /// acts on over it.
    fn render_page(&self, area: (f32, f32), t: &Tokens, cx: &App) -> AnyElement {
        let mut page = div().relative().flex_none().w(px(area.0)).h(px(area.1)).rounded(px(8.)).bg(t.well_bg).overflow_hidden();
        let Some(frame) = self.frame.clone() else {
            let waiting = if self.model.taken_over { "Opening your window…" } else { "Waiting for the page…" };
            return page
                .flex()
                .items_center()
                .justify_center()
                .child(div().text_size(px(13.)).text_color(t.text_muted).child(waiting))
                .into_any_element();
        };
        let ((x0, y0), scale) = model::fit(self.model.viewport, area);
        let (vw, vh) = (self.model.viewport.0 as f32, self.model.viewport.1 as f32);
        page = page.child(img(frame.clone()).absolute().left(px(x0)).top(px(y0)).w(px(vw * scale)).h(px(vh * scale)).rounded(px(8.)));
        let Some(aim) = self.model.aim(Instant::now()) else {
            return page.into_any_element();
        };
        let [rx, ry, rw, rh] = aim.target.rect.map(|value| value as f32);
        let (left, top) = (x0 + rx * scale - 4., y0 + ry * scale - 4.);
        let (width, height) = (rw * scale + 8., rh * scale + 8.);
        // The tag sits above or below the outline, where it covers less of
        // the page's text (then of its buttons and images), counting what
        // comes within 4 px of it too; by the drawn pixels when the page
        // gave no boxes. Its width is estimated: 12 px medium runs about
        // 6.6 px a character.
        let tag_width = aim.target.tag.chars().count() as f32 * 6.6 + 16.;
        let tag_left = left.min(area.0 - tag_width).max(0.);
        const CLEAR: f32 = 4.;
        let tag_rect =
            |tag_top: f32| [tag_left - CLEAR, tag_top - CLEAR, tag_width + 2. * CLEAR, model::TAG_HEIGHT + 2. * CLEAR];
        let tag_top = match &aim.target.nearby {
            Some(nearby) => model::tag_top(top, height, area.1, |tag_top| {
                model::covered(nearby, |x, y| (x0 + x as f32 * scale, y0 + y as f32 * scale), tag_rect(tag_top))
            }),
            None => {
                let frame_size = frame.size(0);
                let (frame_w, frame_h) = (i32::from(frame_size.width) as f32, i32::from(frame_size.height) as f32);
                let (kx, ky) = (frame_w / (vw * scale).max(1.), frame_h / (vh * scale).max(1.));
                let pixels = frame.as_bytes(0).unwrap_or_default();
                model::tag_top(top, height, area.1, |tag_top| {
                    let [x, y, w, h] = tag_rect(tag_top);
                    model::ink(pixels, frame_w as usize, [(x - x0) * kx, (y - y0) * ky, w * kx, h * ky])
                })
            },
        };
        page = page
            .child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(8.))
                    .border_2()
                    .border_color(t.accent),
            )
            .child(
                div()
                    .absolute()
                    .left(px(tag_left))
                    .top(px(tag_top))
                    .h(px(model::TAG_HEIGHT))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .bg(t.accent)
                    .whitespace_nowrap()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.on_primary)
                    .child(aim.target.tag.clone()),
            );
        if let Some((px_, py_)) = aim.target.point {
            let (x, y) = (x0 + px_ as f32 * scale, y0 + py_ as f32 * scale);
            let ripple = motion::duration(RIPPLE, cx);
            let ring = |size: f32, opacity: f32| {
                div()
                    .absolute()
                    .left(px(x - size / 2.))
                    .top(px(y - size / 2.))
                    .size(px(size))
                    .rounded_full()
                    .bg(t.accent.opacity(opacity))
            };
            page = if ripple.is_zero() {
                page.child(ring(22., 0.35))
            } else {
                page.child(
                    ring(22., 0.35).with_animation(
                        ElementId::NamedInteger("browser-live-ripple".into(), aim.seq),
                        Animation::new(ripple).with_easing(ease_out_quint()),
                        move |ring, delta| {
                            let size = 8. + 26. * delta;
                            ring.left(px(x - size / 2.)).top(px(y - size / 2.)).size(px(size)).opacity(1. - 0.4 * delta)
                        },
                    ),
                )
            };
            let pointer = |path: &'static str, color: Hsla| {
                svg()
                    .absolute()
                    .left(px(x - POINTER_TIP))
                    .top(px(y - POINTER_TIP))
                    .size(px(POINTER))
                    .path(path)
                    .text_color(color)
            };
            page = page
                .child(pointer("icons/cursor/pointer-edge.svg", t.text))
                .child(pointer("icons/cursor/pointer-fill.svg", t.on_primary));
        }
        page.into_any_element()
    }

    fn render_caption(&self, hold: Hold, ended: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let who = self.who().to_owned();
        let caption = self.model.caption();
        let (text, mut detail) = if ended {
            ("Ended".to_owned(), Some(format!("{who}’s turn is over · {}", display_url(&self.model.url))))
        } else if self.stopping {
            ("Stopping the browser…".to_owned(), None)
        } else if hold.want_taken && !self.model.taken_over {
            ("Opening the browser for you…".to_owned(), None)
        } else if self.model.taken_over {
            ("You have the browser".to_owned(), Some(format!("{who} waits until you hand it back")))
        } else if hold.paused && !self.model.running() {
            ("Paused".to_owned(), Some(format!("{who}’s next step waits")))
        } else if let Some(caption) = caption {
            (caption.text, caption.detail)
        } else {
            ("Starting the browser…".to_owned(), None)
        };
        if hold.paused && self.model.running() {
            detail = Some(match detail {
                Some(detail) => format!("{detail} · pausing after this step"),
                None => "pausing after this step".into(),
            });
        }
        let paused = hold.paused;
        let pause_hover = t.hover_bg;
        let stop_hover = t.danger.opacity(0.2);
        let (console, network) = model::tally_line(self.model.tally);
        let dots = self.model.dots().into_iter().map(|dot| {
            let color = match dot {
                Dot::Done | Dot::Running => t.accent,
                Dot::Failed => t.danger,
                Dot::Queued => t.text_muted.opacity(0.45),
            };
            div().flex_none().size(px(6.)).rounded_full().bg(color)
        });
        let muted_mono = |text: String| div().flex_none().whitespace_nowrap().child(text);
        v_flex()
            .flex_none()
            .h(px(CAPTION))
            .px(px(14.))
            .pt(px(7.))
            .gap(px(2.))
            .child(
                h_flex()
                    .h(px(28.))
                    .gap(px(14.))
                    .child(div().flex_none().text_size(px(14.)).text_color(t.text).whitespace_nowrap().child(text))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(13.))
                            .text_color(t.text_muted)
                            .children(detail),
                    )
                    .when(!ended, |row| {
                        row.child(
                            div()
                                .id("browser-live-pause")
                                .flex_none()
                                .size(px(28.))
                                .rounded(px(7.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |style| style.bg(pause_hover))
                                .tooltip({
                                    let control = self.control.clone();
                                    move |window, cx| {
                                        let control = control.clone();
                                        Tooltip::element(move |_, _| {
                                            if control.hold().paused { "Resume" } else { "Pause before the next step" }
                                        })
                                        .build(window, cx)
                                    }
                                })
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.control.set_paused(!view.control.hold().paused);
                                    cx.notify();
                                }))
                                .child(Icon::new(if paused { IconName::Play } else { IconName::Pause }).size(px(15.)).text_color(t.text_secondary)),
                        )
                    .child(
                        div()
                            .id("browser-live-stop")
                            .flex_none()
                            .h(px(28.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .rounded(px(8.))
                            .bg(t.danger.opacity(0.12))
                            .cursor_pointer()
                            .hover(move |style| style.bg(stop_hover))
                            .tooltip(|window, cx| Tooltip::new("Fail the step and close the browser").build(window, cx))
                            .text_size(px(13.5))
                            .text_color(t.danger)
                            .child("Stop")
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.stopping = true;
                                view.control.stop();
                                cx.notify();
                            })),
                    )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .h(px(14.))
                    .gap(px(14.))
                    .overflow_hidden()
                    .child(h_flex().flex_none().gap(px(6.)).children(dots))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(12.))
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .line_height(px(14.))
                            .text_color(t.text_muted)
                            .child(muted_mono(console))
                            .child(muted_mono("·".into()))
                            .child(muted_mono(network)),
                    ),
            )
            .into_any_element()
    }

    fn render_chip(&self, ended: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let caption = if ended {
            ended_line(&self.model.url)
        } else {
            self.model.caption().map(|caption| caption.text).unwrap_or_default()
        };
        h_flex()
            .id("browser-live-chip")
            .absolute()
            // An ended task's chip docks at the bottom right, clear of
            // the board's header and tabs; a live one stays where its
            // window was.
            .map(|chip| {
                if ended {
                    chip.right(px(MARGIN)).bottom(px(MARGIN))
                } else {
                    chip.right(px(self.place.right)).top(px(self.place.top))
                }
            })
            .h(px(32.))
            .max_w(px(self.place.width))
            .pl(px(10.))
            .pr(px(12.))
            .gap(px(8.))
            .rounded_full()
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .occlude()
            .cursor_pointer()
            .tooltip(|window, cx| Tooltip::new("Show the browser").build(window, cx))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.collapsed = false;
                cx.notify();
            }))
            .child(div().flex_none().size(px(6.)).rounded_full().bg(if ended { t.text_muted } else { t.accent }))
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(self.title(cx)))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child(caption),
            )
            .into_any_element()
    }
}

impl Render for LiveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        if self.collapsed {
            let ended = self.turn_ended(self.control.hold(), cx);
            return self.render_chip(ended, &t, cx);
        }
        let hold = self.control.hold();
        let ended = self.turn_ended(hold, cx);
        let area = cx.try_global::<LiveGlobal>().map(|global| global.area.get().size).unwrap_or_default();
        if !self.maximized {
            self.place = self.place.clamped(area);
        }
        let (width, height) = if self.maximized {
            ((f32::from(area.width) - 2. * MARGIN).max(MIN_WIDTH), (f32::from(area.height) - 2. * MARGIN).max(MIN_HEIGHT))
        } else {
            self.size()
        };
        // Inside the card's 1 px border.
        let page = (width - 2. - 2. * PAD, (height - 2. - HEADER - PAD - CAPTION).max(0.));
        let entity = cx.entity();
        let card = v_flex()
            .id("browser-live")
            .absolute()
            .w(px(width))
            .h(px(height))
            .rounded(px(14.))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            // The pointer ends a drag over the card itself (it follows the
            // pointer), which hides the area's drop handlers below it.
            .on_drop::<MoveLive>(|drag, _, cx| drag.0.update(cx, |view, _| view.remember()))
            .on_drop::<ResizeLive>(|drag, _, cx| drag.0.update(cx, |view, _| view.remember()))
            .map(|card| {
                if self.maximized {
                    card.left(px(MARGIN)).top(px(MARGIN))
                } else {
                    card.right(px(self.place.right)).top(px(self.place.top))
                }
            })
            .child(self.render_header(hold, ended, &t, cx))
            .child(div().flex_none().px(px(PAD)).pt(px(PAD)).child(self.render_page(page, &t, cx)))
            .child(self.render_caption(hold, ended, &t, cx))
            .when(!self.maximized, |card| {
                card.child(
                    div()
                        .id("browser-live-resize")
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .size(px(16.))
                        .cursor(CursorStyle::ResizeUpLeftDownRight)
                        .on_drag(ResizeLive(entity), |_, _, _, cx| cx.new(|_| NoGhost)),
                )
            });
        card.into_any_element()
    }
}

/// The chip's line once the browser's turn is over: `Ended · localhost:5175`.
fn ended_line(url: &str) -> String {
    let page = display_url(url);
    if page.is_empty() { "Ended".into() } else { format!("Ended · {page}") }
}

/// A screencast frame as a texture (BGRA, as GPUI draws them).
fn decode_jpeg(jpeg: &[u8]) -> Option<Arc<RenderImage>> {
    let mut rgba = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn windows_show_over_their_own_project_named() {
        let root = Path::new("/work/tiny-git");
        assert!(shown_in(root, root));
        assert!(shown_in(root, &root.join("src")));
        assert!(shown_in(root, &crate::shell::branches::task_trees(root).join("flock-1")), "a task on a new branch");
        assert!(!shown_in(root, Path::new("/work/minecraft-clone")), "another project's browser");
        assert!(!shown_in(root, Path::new("/work/tiny-git-2")));
        assert_eq!(
            heading(Path::new("/work/minecraft-clone"), Some("Build the voxel game"), "Flock"),
            "minecraft-clone · Build the voxel game · Flock’s browser"
        );
        assert_eq!(heading(Path::new("/work/minecraft-clone/.dove/worktrees/a"), None, "Web"), "minecraft-clone · Web’s browser");
    }

    #[test]
    fn windows_say_ended_once_the_task_stops_running() {
        use dove_agents::Status;
        for running in [Status::Starting, Status::Working, Status::NeedsYou] {
            assert_eq!(phase_of(Some(&running), false), Phase::Live, "{running:?}: still live");
        }
        for resting in [Status::Idle, Status::Interrupted] {
            assert_eq!(phase_of(Some(&resting), false), Phase::Resting, "{resting:?}: waits for you");
        }
        for over in [Status::Done, Status::Exited, Status::Failed("x".into())] {
            assert_eq!(phase_of(Some(&over), false), Phase::Over, "{over:?}: finished");
            assert_eq!(phase_of(Some(&over), true), Phase::Live, "{over:?}: the user has the browser");
        }
        assert_eq!(phase_of(None, false), Phase::Over, "the task is gone");
        assert_eq!(ended_line("http://localhost:5175/"), "Ended · localhost:5175");
        assert_eq!(ended_line(""), "Ended");
    }

    #[test]
    fn ended_windows_stay_put_away_until_the_agent_browses_again() {
        assert_eq!(put_away_as(Phase::Live, Phase::Resting), Some(Away::Chip), "waits for you: its chip");
        assert_eq!(put_away_as(Phase::Live, Phase::Over), Some(Away::Hidden), "Done: gone");
        assert_eq!(put_away_as(Phase::Resting, Phase::Over), Some(Away::Hidden));
        for still in [Phase::Live, Phase::Resting, Phase::Over] {
            assert_eq!(put_away_as(still, still), None, "{still:?} again (a redraw, a project switch): no change");
            assert_eq!(put_away_as(still, Phase::Live), None);
        }
        assert_eq!(put_away_as(Phase::Over, Phase::Resting), None);
        let step = LiveEvent::Step(dove_agent::tools::browser::live::LiveStep {
            call_id: "c".into(),
            op: "click".into(),
            caption: "Clicking “Play”".into(),
            action: true,
            burst: 1,
            index: 1,
        });
        assert!(wakes(true, &step), "the agent uses the browser again");
        assert!(wakes(true, &LiveEvent::Queued { burst: 2, ops: 1 }));
        assert!(!wakes(false, &step), "a window the user hid while live stays hidden");
        assert!(!wakes(true, &LiveEvent::Url("http://localhost:5173/".into())));
        assert!(!wakes(true, &LiveEvent::Frame { jpeg: Arc::from(&[][..]), viewport: (1., 1.) }));
    }

    #[test]
    fn ended_chips_do_not_pile_up() {
        assert_eq!(drawn(&[]), Vec::<bool>::new());
        assert_eq!(drawn(&[false, false]), [true, true], "live windows all show");
        assert_eq!(drawn(&[true, false, true, true]), [false, true, false, true], "the newest ended chip only");
    }

    #[test]
    fn places_stay_usable_in_their_area() {
        let area = size(px(1200.), px(800.));
        assert_eq!(Place::default().clamped(area), Place::default());
        let tiny = Place { right: 10., top: 10., width: 100., height: 50. }.clamped(area);
        assert_eq!((tiny.width, tiny.height), (MIN_WIDTH, MIN_HEIGHT));
        let off = Place { right: 5000., top: -40., width: 540., height: 436. }.clamped(area);
        assert_eq!(off.right, 1200. - KEEP, "dragged off the left: a strip stays");
        assert_eq!(off.top, 0.);
        let off = Place { right: -1000., top: 5000., width: 540., height: 436. }.clamped(area);
        assert_eq!(off.right, KEEP - 540., "dragged off the right: a strip stays");
        assert_eq!(off.top, 800. - HEADER, "its header stays reachable");
    }

    #[test]
    fn frames_decode_to_bgra() {
        let mut jpeg = Vec::new();
        let pixels = image::RgbImage::from_pixel(4, 2, image::Rgb([200, 30, 10]));
        image::DynamicImage::ImageRgb8(pixels)
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let image = decode_jpeg(&jpeg).unwrap();
        let bytes = image.as_bytes(0).unwrap();
        assert!(bytes[2] > 150 && bytes[0] < 60, "red lands in the third byte: {:?}", &bytes[..4]);
        assert!(decode_jpeg(b"not a jpeg").is_none());
    }
}
