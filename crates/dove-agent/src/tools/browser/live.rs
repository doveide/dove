//! What the embedding app shows of an agent's browser while it runs (dove's
//! floating live view), and what the user does there.
//!
//! A browser session (from the `open` that starts a browser until it quits)
//! is one [`LiveFeed`]: the page as a screencast (`Page.startScreencast`,
//! frames only when the page changes), each op as it starts with the
//! element it acts on and the point it clicks, how it ended and what it
//! read, the console and network tallies, the address. Its [`LiveControl`]
//! is the user's side: Pause holds the agent's next op, Take over relaunches
//! the browser headed on the same profile and page and holds the agent
//! until Hand back, Stop fails the op in flight and closes the browser.
//! A thread per session carries out what needs the browser (relaunching,
//! reloading, closing), taking turns with the agent's calls.

use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use base64::Engine;
use dove_llm::{AbortSignal, Json};
use serde_json::json;

use super::{
    cdp::Observed,
    chrome::{self, Browser, CALL_TIMEOUT},
    util,
};

/// How long the outline shows before the action, when someone watches.
const AIM_LEAD: Duration = Duration::from_millis(250);
/// The longest read value the caption shows.
const READ_CHARS: usize = 48;
const SCREENCAST: (u32, u32) = (1280, 800);

/// The embedding app's view of the browser (dove's live view).
pub trait BrowserWatch: Send + Sync {
    /// A browser session starts; its events end when it does.
    fn started(&self, feed: LiveFeed);
}

impl std::fmt::Debug for dyn BrowserWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserWatch")
    }
}

/// One browser session, as the app sees it.
pub struct LiveFeed {
    /// Unique in the process.
    pub id: u64,
    /// The worker whose browser it is; `None` for the lead.
    pub agent: Option<String>,
    /// Closed when the session ends.
    pub events: smol::channel::Receiver<LiveEvent>,
    pub control: Arc<LiveControl>,
}

/// Console errors, requests and failed requests since the session started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub errors: usize,
    pub requests: usize,
    pub failed: usize,
}

impl Tally {
    pub(super) fn plus(self, other: Self) -> Self {
        Self { errors: self.errors + other.errors, requests: self.requests + other.requests, failed: self.failed + other.failed }
    }

    pub(super) fn minus(self, other: Self) -> Self {
        Self {
            errors: self.errors.saturating_sub(other.errors),
            requests: self.requests.saturating_sub(other.requests),
            failed: self.failed.saturating_sub(other.failed),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiveEvent {
    /// The page changed: a JPEG of the viewport, and the viewport's size in
    /// CSS px (what [`LiveTarget`] boxes are in).
    Frame { jpeg: Arc<[u8]>, viewport: (f64, f64) },
    /// The current tab's address.
    Url(String),
    /// `ops` calls of burst `burst` came in so far (calls the model made
    /// together, waiting their turn on the browser).
    Queued { burst: u64, ops: usize },
    /// An op starts.
    Step(LiveStep),
    /// The op found its element: the caption names it, the box and the
    /// click point show over the page.
    Aim { call_id: String, caption: String, target: LiveTarget },
    /// The op ended; `read`: the value it read (`eval`).
    Done { call_id: String, ok: bool, read: Option<String> },
    Tally(Tally),
    /// The user took the browser over (headed) or handed it back.
    TakenOver(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveStep {
    pub call_id: String,
    pub op: String,
    /// `Clicking “Bump”`, `Reading the page`.
    pub caption: String,
    /// It acts on the page (click, type, navigate), not only reads it.
    pub action: bool,
    pub burst: u64,
    /// 1-based, in its burst.
    pub index: usize,
}

/// The element an op acts on.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveTarget {
    /// `e5 · button “Bump”`.
    pub tag: String,
    /// Its box in the viewport, CSS px: x, y, width, height.
    pub rect: [f64; 4],
    /// Where it is clicked.
    pub point: Option<(f64, f64)>,
    /// What shows near it, for placing its tag; `None` when the page
    /// couldn't say.
    pub nearby: Option<Nearby>,
}

/// The boxes (viewport CSS px: x, y, width, height) of what shows above
/// and below an element, outside it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Nearby {
    /// Lines of text and form fields.
    pub text: Vec<[f64; 4]>,
    /// Buttons, images and other boxes without text of their own.
    pub controls: Vec<[f64; 4]>,
}

impl Nearby {
    /// What [`NEARBY_JS`] returned.
    pub(super) fn parse(value: &Json) -> Option<Self> {
        let boxes = |key: &str| -> Option<Vec<[f64; 4]>> {
            value[key]
                .as_array()?
                .iter()
                .map(|rect| {
                    let rect = rect.as_array().filter(|rect| rect.len() == 4)?;
                    let number = |at: usize| rect[at].as_f64();
                    Some([number(0)?, number(1)?, number(2)?, number(3)?])
                })
                .collect()
        };
        Some(Self { text: boxes("text")?, controls: boxes("controls")? })
    }
}

/// A function of an element's box (viewport CSS px) that returns what
/// [`Nearby::parse`] reads: the boxes within 160 px above or below it
/// (where its tag can go at any view size) whose middle is outside it.
pub(super) const NEARBY_JS: &str = "(x, y, w, h) => {
  const band = 160, most = 300, text = [], controls = [];
  const keep = (list, r) => {
    if (list.length >= most || r.width <= 0 || r.height <= 0) return;
    if (r.bottom < y - band || r.top > y + h + band || r.right < 0 || r.left > innerWidth) return;
    const mx = r.left + r.width / 2, my = r.top + r.height / 2;
    if (mx >= x && mx <= x + w && my >= y && my <= y + h) return;
    list.push([r.left, r.top, r.width, r.height].map(Math.round));
  };
  const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  for (let node = walker.nextNode(), seen = 0; node && seen < 5000; node = walker.nextNode(), seen++) {
    if (!node.data.trim()) continue;
    range.selectNodeContents(node);
    for (const r of range.getClientRects()) keep(text, r);
  }
  for (const e of document.querySelectorAll('input:not([type=hidden]):not([type=checkbox]):not([type=radio]), textarea, select')) keep(text, e.getBoundingClientRect());
  for (const e of document.querySelectorAll('button, img, svg, video, canvas, [role=button], input[type=checkbox], input[type=radio]')) keep(controls, e.getBoundingClientRect());
  return { text, controls };
}";

/// The user's side of a session, and where the agent's calls wait for it.
#[derive(Default)]
pub struct LiveControl {
    hold: Mutex<Hold>,
    changed: Condvar,
    kill: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for LiveControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveControl").field(&self.hold()).finish()
    }
}

/// What the user asked of a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hold {
    pub paused: bool,
    /// Take over was pressed (until Hand back).
    pub want_taken: bool,
    /// The user has the browser.
    pub taken: bool,
    /// A reload is pending.
    pub reload: bool,
    pub stopped: bool,
    /// The session is over.
    pub ended: bool,
    /// The view shows (the agent then lets the outline show before acting).
    pub shown: bool,
}

impl Hold {
    /// Whether the agent's next op waits.
    pub fn holds(&self) -> bool {
        !self.stopped && !self.ended && (self.paused || self.want_taken || self.taken)
    }
}

/// What the session's thread does next.
#[derive(Debug, PartialEq)]
enum Job {
    End,
    Stop,
    /// Take over (`true`) or hand back.
    Switch(bool),
    Reload,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) const STOPPED: &str =
    "The user stopped the browser (Stop in dove's live view); it is closed. Open it again only if the task still needs it.";

impl LiveControl {
    pub fn hold(&self) -> Hold {
        *lock(&self.hold)
    }

    fn update(&self, change: impl FnOnce(&mut Hold)) {
        change(&mut lock(&self.hold));
        self.changed.notify_all();
    }

    /// Hold (or let go of) the agent's next op.
    pub fn set_paused(&self, paused: bool) {
        self.update(|hold| hold.paused = paused);
    }

    /// Relaunch the browser headed for the user; the agent waits.
    pub fn take_over(&self) {
        self.update(|hold| hold.want_taken = true);
    }

    /// Back to the agent, headless again.
    pub fn hand_back(&self) {
        self.update(|hold| hold.want_taken = false);
    }

    pub fn reload(&self) {
        self.update(|hold| hold.reload = true);
    }

    pub fn set_shown(&self, shown: bool) {
        self.update(|hold| hold.shown = shown);
    }

    /// Fail the op in flight (the browser dies at once) and close the
    /// session.
    pub fn stop(&self) {
        self.update(|hold| hold.stopped = true);
        if let Some(kill) = lock(&self.kill).as_ref() {
            kill();
        }
    }

    fn set_kill(&self, kill: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.kill) = Some(kill);
    }

    fn end(&self) {
        self.update(|hold| hold.ended = true);
    }

    /// Block while the user holds the agent's ops; the reason to fail when
    /// stopped or cancelled.
    pub(super) fn wait_turn(&self, abort: &AbortSignal) -> Result<(), String> {
        let mut hold = lock(&self.hold);
        loop {
            if hold.stopped && !hold.ended {
                return Err(STOPPED.into());
            }
            if !hold.holds() {
                return Ok(());
            }
            if abort.is_aborted() {
                return Err("Cancelled.".into());
            }
            hold = self.changed.wait_timeout(hold, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// The next thing the session's thread does (blocks until there is one).
    fn next_job(&self) -> Job {
        let mut hold = lock(&self.hold);
        loop {
            if let Some(job) = job_of(&mut hold) {
                return job;
            }
            hold = self.changed.wait(hold).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn job_of(hold: &mut Hold) -> Option<Job> {
    if hold.ended {
        return Some(Job::End);
    }
    if hold.stopped {
        return Some(Job::Stop);
    }
    if hold.want_taken != hold.taken {
        return Some(Job::Switch(hold.want_taken));
    }
    if std::mem::take(&mut hold.reload) {
        return Some(Job::Reload);
    }
    None
}

/// Calls the model made together form a burst: each knows its place in it
/// and how many came (`step 2 of 3`). A burst ends when all its calls did.
#[derive(Debug, Default)]
pub(super) struct Burst {
    id: u64,
    entered: usize,
    started: usize,
    finished: usize,
}

impl Burst {
    /// A call came in: its burst and the burst's size so far.
    pub fn enter(&mut self) -> (u64, usize) {
        if self.entered == self.finished {
            *self = Self { id: self.id + 1, ..Self::default() };
        }
        self.entered += 1;
        (self.id, self.entered)
    }

    /// A call got the browser: its burst and place.
    pub fn start(&mut self) -> (u64, usize) {
        self.started += 1;
        (self.id, self.started)
    }

    /// A call ended (or gave up before starting).
    pub fn finish(&mut self) {
        self.finished = (self.finished + 1).min(self.entered);
    }
}

/// Ops that act on the page; the others only read it.
pub(super) fn is_action(op: &str) -> bool {
    matches!(op, "open" | "navigate" | "back" | "reload" | "click" | "type" | "press" | "select" | "scroll" | "close")
}

/// An address as the view shows it: `localhost:4321/a`, a file's name.
pub fn display_url(url: &str) -> String {
    let url = url.trim();
    if let Some(path) = url.strip_prefix("file:///").or_else(|| url.strip_prefix("file://")) {
        return path.rsplit('/').find(|part| !part.is_empty()).unwrap_or(path).replace("%20", " ");
    }
    let bare = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    match bare.split_once('/') {
        Some((host, "")) => host.to_owned(),
        _ => bare.to_owned(),
    }
}

/// `e5 · button “Bump”` and the name (`Bump`) of an element labelled
/// `button "Bump" [ref=e5]` (see `Call::label`).
pub(super) fn tag(node: i64, label: &str) -> (String, Option<String>) {
    let described = label.split(" [ref=").next().unwrap_or(label).trim();
    let (role, name) = match described.split_once(" \"") {
        Some((role, rest)) => (role, Some(rest.strip_suffix('"').unwrap_or(rest).to_owned())),
        None => (described, None),
    };
    let tag = match &name {
        Some(name) => format!("e{node} · {role} “{name}”"),
        None => format!("e{node} · {role}"),
    };
    (tag, name)
}

/// What an op is doing, for the caption: `name` is its element's, once
/// found.
pub(super) fn caption(op: &str, args: &Json, name: Option<&str>) -> String {
    let text = |key: &str| util::str_arg(args, key).map(str::trim).filter(|value| !value.is_empty());
    let quoted = |value: &str| format!("“{}”", super::cdp::clip(value, 40));
    let element = name.map(quoted).or_else(|| {
        text("ref")
            .map(|r| r.trim_matches(['[', ']']).trim_start_matches("ref=").to_owned())
            .or_else(|| text("name").map(quoted))
            .or_else(|| text("selector").map(str::to_owned))
            .or_else(|| text("role").map(str::to_owned))
    });
    let on = |verb: &str, fallback: &str| match &element {
        Some(element) => format!("{verb} {element}"),
        None => fallback.to_owned(),
    };
    match op {
        "open" => text("url").map_or_else(|| "Opening a tab".to_owned(), |url| format!("Opening {}", display_url(url))),
        "navigate" => text("url").map_or_else(|| "Navigating".to_owned(), |url| format!("Going to {}", display_url(url))),
        "back" => "Going back".into(),
        "reload" => "Reloading".into(),
        "snapshot" => on("Reading", "Reading the page"),
        "text" => on("Reading the text of", "Reading the page's text"),
        "screenshot" => on("Taking a screenshot of", "Taking a screenshot"),
        "click" => on("Clicking", "Clicking"),
        "type" => on("Typing into", "Typing"),
        "press" => {
            let keys = text("key").unwrap_or("keys");
            match &element {
                Some(element) => format!("Pressing {keys} in {element}"),
                None => format!("Pressing {keys}"),
            }
        }
        "select" => {
            let value = match args.get("value") {
                Some(Json::String(value)) => quoted(value),
                Some(Json::Array(values)) => values.iter().filter_map(Json::as_str).map(quoted).collect::<Vec<_>>().join(", "),
                _ => String::new(),
            };
            match &element {
                Some(element) => format!("Choosing {value} in {element}"),
                None => format!("Choosing {value}"),
            }
        }
        "scroll" => on("Scrolling to", "Scrolling"),
        "wait" => match (text("text"), text("selector")) {
            (Some(text), _) => format!("Waiting for {}", quoted(text)),
            (None, Some(selector)) => format!("Waiting for {selector}"),
            (None, None) => "Waiting for the network".into(),
        },
        "eval" => on("Reading", "Running script"),
        "console" => "Reading the console".into(),
        "network" => "Checking the network".into(),
        "tabs" => "Listing tabs".into(),
        "close" => "Closing the tab".into(),
        other => other.to_owned(),
    }
}

/// The value an op read, as the caption shows it: its first line, cut.
pub(super) fn read_value(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(super::cdp::clip(line, READ_CHARS))
}

/// The box of an element's first quad (viewport CSS px).
pub(super) fn quad_rect(quads: &[Json]) -> Option<[f64; 4]> {
    quads.iter().find_map(|quad| {
        let points: Vec<f64> = quad.as_array()?.iter().filter_map(Json::as_f64).collect();
        if points.len() != 8 {
            return None;
        }
        let xs = [points[0], points[2], points[4], points[6]];
        let ys = [points[1], points[3], points[5], points[7]];
        let left = xs.iter().copied().fold(f64::INFINITY, f64::min);
        let right = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let top = ys.iter().copied().fold(f64::INFINITY, f64::min);
        let bottom = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (right - left >= 1.0 && bottom - top >= 1.0).then_some([left, top, right - left, bottom - top])
    })
}

/// A watched session.
struct Mirror {
    events: smol::channel::Sender<LiveEvent>,
    control: Arc<LiveControl>,
    /// The browser it watches ([`Browser::launch_id`]); 0 before one.
    attached: u64,
    /// The session of the tab being screencast, shared with the observer
    /// (which tells its navigations).
    casting: Arc<Mutex<Option<String>>>,
    url: Arc<Mutex<String>>,
    /// Tallies of the browsers before this one, and this one's latest.
    base: Tally,
    raw: Arc<Mutex<Tally>>,
}

impl Mirror {
    fn send(&self, event: LiveEvent) {
        let _ = self.events.try_send(event);
    }
}

struct State {
    burst: Burst,
    mirror: Option<Mirror>,
    /// The worker whose browser this is (`ToolCx::agent`; `None`: the lead).
    agent: Option<String>,
}

static SESSIONS: AtomicU64 = AtomicU64::new(1);

/// One agent's browser and what is shown of it.
pub(super) struct Live {
    pub slot: Mutex<Option<Browser>>,
    watch: Option<Arc<dyn BrowserWatch>>,
    state: Mutex<State>,
}

/// The live side of one call.
pub(super) struct LiveCall {
    events: smol::channel::Sender<LiveEvent>,
    call_id: String,
    op: String,
    /// The view shows: let the outline show before acting.
    lead: bool,
}

impl LiveCall {
    /// The op found its element (`label` as `Call::label` gives it).
    pub fn aim(
        &self,
        args: &Json,
        node: i64,
        label: &str,
        rect: Option<[f64; 4]>,
        point: Option<(f64, f64)>,
        nearby: Option<Nearby>,
    ) {
        let (tag, name) = tag(node, label);
        let caption = caption(&self.op, args, name.as_deref());
        let Some(rect) = rect else { return };
        let target = LiveTarget { tag, rect, point, nearby };
        let _ = self.events.try_send(LiveEvent::Aim { call_id: self.call_id.clone(), caption, target });
        if self.lead && is_action(&self.op) {
            thread::sleep(AIM_LEAD);
        }
    }
}

impl Live {
    pub fn new(watch: Option<Arc<dyn BrowserWatch>>) -> Self {
        Self { slot: Mutex::new(None), watch, state: Mutex::new(State { burst: Burst::default(), mirror: None, agent: None }) }
    }

    pub fn browser(&self) -> MutexGuard<'_, Option<Browser>> {
        lock(&self.slot)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn control(&self) -> Option<Arc<LiveControl>> {
        self.state().mirror.as_ref().map(|mirror| mirror.control.clone())
    }

    /// A call came in.
    pub fn enter(&self) {
        let mut state = self.state();
        let (burst, ops) = state.burst.enter();
        if let Some(mirror) = &state.mirror {
            mirror.send(LiveEvent::Queued { burst, ops });
        }
    }

    /// A call gave up before it started.
    pub fn leave(&self) {
        self.state().burst.finish();
    }

    /// A call of `agent`'s starts, holding the browser. `open` without a
    /// browser starts the session's view at once, so it shows the browser
    /// coming up.
    pub fn start(
        self: &Arc<Self>,
        call_id: &str,
        agent: Option<&str>,
        op: &str,
        args: &Json,
        has_browser: bool,
    ) -> Option<LiveCall> {
        let mut state = self.state();
        if state.agent.as_deref() != agent {
            state.agent = agent.map(str::to_owned);
        }
        let (burst, index) = state.burst.start();
        if state.mirror.is_none() && op == "open" && !has_browser {
            self.begin(&mut state);
        }
        let mirror = state.mirror.as_ref()?;
        // The burst's size so far, for a view that opened within it.
        mirror.send(LiveEvent::Queued { burst, ops: state.burst.entered.max(index) });
        mirror.send(LiveEvent::Step(LiveStep {
            call_id: call_id.to_owned(),
            op: op.to_owned(),
            caption: caption(op, args, None),
            action: is_action(op),
            burst,
            index,
        }));
        Some(LiveCall {
            events: mirror.events.clone(),
            call_id: call_id.to_owned(),
            op: op.to_owned(),
            lead: mirror.control.hold().shown,
        })
    }

    /// A call ended.
    pub fn finish(&self, call: Option<&LiveCall>, ok: bool, read: Option<String>) {
        let mut state = self.state();
        state.burst.finish();
        if let (Some(call), Some(mirror)) = (call, &state.mirror) {
            mirror.send(LiveEvent::Done { call_id: call.call_id.clone(), ok, read });
        }
    }

    /// Whether the user stopped the session.
    pub fn stopped(&self) -> bool {
        self.state().mirror.as_ref().is_some_and(|mirror| mirror.control.hold().stopped)
    }

    /// Start a session's view, and its thread.
    fn begin(self: &Arc<Self>, state: &mut State) {
        let Some(watch) = &self.watch else { return };
        let (events, receiver) = smol::channel::unbounded();
        let control = Arc::new(LiveControl::default());
        let id = SESSIONS.fetch_add(1, Ordering::Relaxed);
        watch.started(LiveFeed { id, agent: state.agent.clone(), events: receiver, control: control.clone() });
        state.mirror = Some(Mirror {
            events,
            control: control.clone(),
            attached: 0,
            casting: Arc::default(),
            url: Arc::default(),
            base: Tally::default(),
            raw: Arc::default(),
        });
        let live = Arc::clone(self);
        let spawned = thread::Builder::new().name("dove-browser-live".into()).spawn(move || live.control_loop(&control));
        if let Err(error) = spawned {
            log::warn!("browser live view: no control thread: {error}");
        }
    }

    /// Bring the view in line with the browser (call holding it): start or
    /// end the session, watch a relaunched browser, screencast the current
    /// tab.
    pub fn sync(self: &Arc<Self>, slot: &mut Option<Browser>, abort: &AbortSignal) {
        let mut state = self.state();
        let Some(browser) = slot.as_mut() else {
            if let Some(mirror) = state.mirror.take() {
                mirror.control.end();
                mirror.events.close();
            }
            return;
        };
        if state.mirror.is_none() {
            self.begin(&mut state);
        }
        let Some(mirror) = state.mirror.as_mut() else { return };
        if mirror.attached != browser.launch_id {
            attach(mirror, browser);
        }
        cast(mirror, browser, abort);
    }

    /// Whether `control` is the session's now.
    fn owns(&self, control: &Arc<LiveControl>) -> bool {
        self.state().mirror.as_ref().is_some_and(|mirror| Arc::ptr_eq(&mirror.control, control))
    }

    fn emit(&self, event: LiveEvent) {
        if let Some(mirror) = &self.state().mirror {
            mirror.send(event);
        }
    }

    fn url(&self) -> String {
        self.state().mirror.as_ref().map(|mirror| lock(&mirror.url).clone()).unwrap_or_default()
    }

    /// The session's thread: what the user asks that needs the browser,
    /// done between the agent's calls.
    fn control_loop(self: Arc<Self>, control: &Arc<LiveControl>) {
        let abort = AbortSignal::default();
        // Whether the agent's own browser was headed, while taken over.
        let mut agent_headed = false;
        loop {
            let job = control.next_job();
            if job == Job::End {
                return;
            }
            let mut slot = self.browser();
            if !self.owns(control) {
                return;
            }
            match job {
                Job::End => return,
                Job::Stop => {
                    *slot = None;
                    self.sync(&mut slot, &abort);
                    return;
                }
                Job::Reload => {
                    if let Some(browser) = slot.as_ref()
                        && let Ok(tab) = browser.tab(None)
                    {
                        let _ = browser.call(Some(&tab), "Page.reload", json!({}), CALL_TIMEOUT, &abort);
                    }
                }
                Job::Switch(take) => {
                    let Some(browser) = slot.take() else {
                        control.update(|hold| {
                            hold.taken = false;
                            hold.want_taken = false;
                        });
                        continue;
                    };
                    let headed = if take {
                        agent_headed = browser.headed;
                        true
                    } else {
                        agent_headed
                    };
                    let switched = if browser.headed == headed && browser.alive() {
                        Ok(browser)
                    } else {
                        chrome::relaunch(browser, headed, &self.url(), &abort)
                    };
                    match switched {
                        Ok(browser) => {
                            *slot = Some(browser);
                            control.update(|hold| hold.taken = take);
                            self.emit(LiveEvent::TakenOver(take));
                        }
                        Err(error) => {
                            log::warn!("browser live view: could not relaunch the browser: {error}");
                            control.update(|hold| {
                                hold.taken = false;
                                hold.want_taken = false;
                            });
                        }
                    }
                    self.sync(&mut slot, &abort);
                }
            }
        }
    }
}

/// Watch a (new) browser: its frames, tallies and navigations, and how to
/// kill it.
fn attach(mirror: &mut Mirror, browser: &Browser) {
    mirror.base = mirror.base.plus(std::mem::take(&mut *lock(&mirror.raw)));
    *lock(&mirror.casting) = None;
    let events = mirror.events.clone();
    let raw = mirror.raw.clone();
    let casting = mirror.casting.clone();
    let url = mirror.url.clone();
    let base = mirror.base;
    browser.cdp.observe(Some(Box::new(move |observed| match observed {
        Observed::Frame { data, viewport } => {
            if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) {
                let _ = events.try_send(LiveEvent::Frame { jpeg: jpeg.into(), viewport });
            }
        }
        Observed::Tally(tally) => {
            *lock(&raw) = tally;
            let _ = events.try_send(LiveEvent::Tally(base.plus(tally)));
        }
        Observed::Navigated { session, url: to } => {
            if lock(&casting).as_deref() == Some(session.as_str()) {
                let mut url = lock(&url);
                if *url != to {
                    url.clone_from(&to);
                    let _ = events.try_send(LiveEvent::Url(to));
                }
            }
        }
    })));
    mirror.control.set_kill(Box::new(browser.killer()));
    mirror.attached = browser.launch_id;
    let tally = browser.cdp.tally();
    *lock(&mirror.raw) = tally;
    mirror.send(LiveEvent::Tally(mirror.base.plus(tally)));
}

/// Screencast the current tab (moving off the one before), and tell its
/// address.
fn cast(mirror: &mut Mirror, browser: &Browser, abort: &AbortSignal) {
    let Ok(tab) = browser.tab(None) else { return };
    let previous = lock(&mirror.casting).clone();
    if previous.as_deref() == Some(tab.session_id.as_str()) {
        return;
    }
    if let Some(previous) = previous {
        let _ = browser.cdp.call("Page.stopScreencast", json!({}), Some(&previous), Duration::from_secs(2), abort);
    }
    let params = json!({ "format": "jpeg", "quality": 80, "maxWidth": SCREENCAST.0, "maxHeight": SCREENCAST.1, "everyNthFrame": 1 });
    if browser.call(Some(&tab), "Page.startScreencast", params, CALL_TIMEOUT, abort).is_ok() {
        *lock(&mirror.casting) = Some(tab.session_id.clone());
    }
    let info = browser.call(None, "Target.getTargetInfo", json!({ "targetId": tab.target_id }), CALL_TIMEOUT, abort);
    if let Some(url) = info.ok().and_then(|info| info["targetInfo"]["url"].as_str().map(str::to_owned)) {
        let mut known = lock(&mirror.url);
        if *known != url {
            known.clone_from(&url);
            mirror.send(LiveEvent::Url(url));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bursts_number_calls_made_together() {
        let mut burst = Burst::default();
        assert_eq!(burst.enter(), (1, 1));
        assert_eq!(burst.enter(), (1, 2), "a second call while the first waits");
        assert_eq!(burst.start(), (1, 1));
        burst.finish();
        assert_eq!(burst.start(), (1, 2));
        assert_eq!(burst.enter(), (1, 3), "one more joins before the burst ends");
        burst.finish();
        assert_eq!(burst.start(), (1, 3));
        burst.finish();
        assert_eq!(burst.enter(), (2, 1), "all ended: the next call starts a new burst");
        burst.finish();
        assert_eq!(burst.enter(), (3, 1), "a call that gave up still ends its burst");
    }

    #[test]
    fn captions_say_what_the_op_does() {
        let caption = |op: &str, args: Json, name: Option<&str>| caption(op, &args, name);
        assert_eq!(caption("click", json!({ "ref": "e5" }), Some("Bump")), "Clicking “Bump”");
        assert_eq!(caption("click", json!({ "ref": "e5" }), None), "Clicking e5");
        assert_eq!(caption("click", json!({ "role": "button", "name": "Go" }), None), "Clicking “Go”");
        assert_eq!(caption("open", json!({ "url": "http://localhost:4321/" }), None), "Opening localhost:4321");
        assert_eq!(caption("snapshot", json!({}), None), "Reading the page");
        assert_eq!(caption("type", json!({ "selector": "#name", "text": "Ann" }), Some("Name")), "Typing into “Name”");
        assert_eq!(caption("press", json!({ "key": "Enter" }), None), "Pressing Enter");
        assert_eq!(caption("select", json!({ "value": ["a", "b"] }), Some("Topic")), "Choosing “a”, “b” in “Topic”");
        assert_eq!(caption("wait", json!({ "text": "Done" }), None), "Waiting for “Done”");
        assert_eq!(caption("eval", json!({ "js": "1" }), None), "Running script");
        assert!(is_action("click") && !is_action("eval") && !is_action("snapshot"));
    }

    #[test]
    fn tags_and_addresses() {
        assert_eq!(tag(5, "button \"Bump\" [ref=e5]"), ("e5 · button “Bump”".to_owned(), Some("Bump".to_owned())));
        assert_eq!(tag(9, "button \"Go\" [ref=e9] (first of 2 matches)").0, "e9 · button “Go”");
        assert_eq!(tag(3, "<div> [ref=e3]"), ("e3 · <div>".to_owned(), None));
        assert_eq!(display_url("http://localhost:4321/"), "localhost:4321");
        assert_eq!(display_url("https://example.com/a?b"), "example.com/a?b");
        assert_eq!(display_url("file:///C:/site/my%20page.html"), "my page.html");
        assert_eq!(read_value("\n  Clicks: 2\nmore"), Some("Clicks: 2".to_owned()));
        assert_eq!(read_value("  "), None);
        let quad = json!([10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0]);
        assert_eq!(quad_rect(&[quad]), Some([10.0, 20.0, 100.0, 40.0]));
    }

    #[test]
    fn pause_and_take_over_hold_the_next_op_and_stop_fails_it() {
        let control = Arc::new(LiveControl::default());
        let abort = AbortSignal::default();
        assert_eq!(control.wait_turn(&abort), Ok(()));
        control.set_paused(true);
        let waiting = {
            let control = control.clone();
            thread::spawn(move || control.wait_turn(&AbortSignal::default()))
        };
        thread::sleep(Duration::from_millis(150));
        assert!(!waiting.is_finished(), "paused: the op waits");
        control.set_paused(false);
        assert_eq!(waiting.join().unwrap(), Ok(()));

        control.take_over();
        assert_eq!(control.next_job(), Job::Switch(true));
        control.update(|hold| hold.taken = true);
        assert!(control.hold().holds(), "taken over: the agent waits");
        control.hand_back();
        assert_eq!(control.next_job(), Job::Switch(false));
        control.update(|hold| hold.taken = false);
        assert!(!control.hold().holds());

        let cancelled = AbortSignal::default();
        control.set_paused(true);
        cancelled.abort();
        assert_eq!(control.wait_turn(&cancelled), Err("Cancelled.".into()));

        let killed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = killed.clone();
        control.set_kill(Box::new(move || flag.store(true, Ordering::SeqCst)));
        control.stop();
        assert!(killed.load(Ordering::SeqCst), "Stop kills the browser at once");
        assert_eq!(control.wait_turn(&abort), Err(STOPPED.into()), "a paused op fails when stopped");
        assert_eq!(control.next_job(), Job::Stop);
        control.end();
        assert_eq!(control.next_job(), Job::End);
        assert_eq!(control.wait_turn(&abort), Ok(()), "an ended session holds nothing");
    }

    #[test]
    fn reload_is_done_once() {
        let control = LiveControl::default();
        control.reload();
        assert_eq!(control.next_job(), Job::Reload);
        assert_eq!(job_of(&mut control.hold()), None);
    }
}
