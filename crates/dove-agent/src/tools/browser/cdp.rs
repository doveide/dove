//! The DevTools connection: one WebSocket to the browser with a session per
//! tab (flat mode), and a reader thread that answers calls and keeps each
//! tab's console messages, network requests and loading state.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use dove_llm::{AbortSignal, Json};
use serde_json::json;

use super::{
    live::Tally,
    problems::{self, News, Told},
    ws,
};

/// Console lines kept per tab between two `console` calls.
const CONSOLE_CAP: usize = 200;
/// Failed and slow requests kept per tab between two `network` calls.
const NETWORK_CAP: usize = 100;
/// Things gone wrong and dialogs answered that are kept per tab for the
/// next result.
const NEWS_CAP: usize = 30;
const MESSAGE_CHARS: usize = 500;
const URL_CHARS: usize = 200;
/// A request slower than this is reported as slow.
pub(super) const SLOW_SECS: f64 = 1.0;
/// A request open this long (long polling) no longer counts against idle.
const LONG_POLL: Duration = Duration::from_secs(10);

pub(super) const CLOSED: &str = "The browser closed the DevTools connection (it exited or crashed).";

pub(super) struct Cdp {
    inner: Arc<Inner>,
}

struct Inner {
    writer: Mutex<ws::Writer>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::Sender<Result<Json, String>>>>,
    state: Mutex<Events>,
    changed: Condvar,
    closed: AtomicBool,
    observer: Mutex<Option<Observer>>,
}

/// What the live view hears of the browser as it happens (see
/// [`Cdp::observe`]).
#[derive(Debug, PartialEq)]
pub(super) enum Observed {
    /// A screencast frame: base64 JPEG, and the CSS viewport it shows.
    Frame { data: String, viewport: (f64, f64) },
    /// The console and network tallies changed.
    Tally(Tally),
    /// A tab's main frame went to `url` (a load, or within the document).
    Navigated { session: String, url: String },
}

pub(super) type Observer = Box<dyn Fn(Observed) + Send + Sync>;

/// Why a wait ended without its condition.
#[derive(Debug, PartialEq)]
pub(super) enum Waited {
    Timeout,
    Aborted,
    Closed,
}

/// Everything the reader thread records.
#[derive(Default)]
pub(super) struct Events {
    /// By session id.
    pub tabs: HashMap<String, TabEvents>,
    /// Popups the reader attached to, for the next call to adopt.
    pub popups: Vec<Popup>,
    /// Popups being attached, by target id.
    attaching: HashSet<String>,
    /// Console errors, requests and failures since the browser started,
    /// over every tab (never drained).
    pub tally: Tally,
}

pub(super) struct Popup {
    pub session_id: String,
    pub target_id: String,
    /// Its address when it was attached (often still `about:blank`).
    pub url: String,
}

/// A command the reader sends without waiting (accepting a dialog,
/// attaching to a popup).
type Outgoing = (&'static str, Json, Option<String>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cdp {
    pub fn connect(port: u16, path: &str) -> Result<Self, String> {
        let (mut reader, writer) = ws::connect(port, path, Duration::from_secs(10))
            .map_err(|error| format!("Cannot connect to the browser's DevTools: {error}"))?;
        let inner = Arc::new(Inner {
            writer: Mutex::new(writer),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            state: Mutex::new(Events::default()),
            changed: Condvar::new(),
            closed: AtomicBool::new(false),
            observer: Mutex::new(None),
        });
        let shared = inner.clone();
        thread::Builder::new()
            .name("dove-browser-devtools".into())
            .spawn(move || shared.read_loop(&mut reader))
            .map_err(|error| format!("Cannot start the DevTools reader: {error}"))?;
        Ok(Self { inner })
    }

    pub fn closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Call `method` (on a tab's session, or the browser) and wait for the
    /// answer, at most `timeout`; the error is the model-facing reason.
    pub fn call(
        &self,
        method: &str,
        params: Json,
        session: Option<&str>,
        timeout: Duration,
        abort: &AbortSignal,
    ) -> Result<Json, String> {
        if self.closed() {
            return Err(CLOSED.into());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        lock(&self.inner.pending).insert(id, sender);
        if let Err(error) = self.inner.send(id, method, &params, session) {
            lock(&self.inner.pending).remove(&id);
            return Err(format!("Cannot reach the browser: {error}"));
        }
        let deadline = Instant::now() + timeout;
        loop {
            match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Disconnected) => return Err(CLOSED.into()),
                Err(RecvTimeoutError::Timeout) => {
                    let cancelled = abort.is_aborted();
                    if cancelled || Instant::now() >= deadline {
                        lock(&self.inner.pending).remove(&id);
                        return Err(if cancelled {
                            "Cancelled.".into()
                        } else {
                            format!("The browser did not answer {method} within {}s.", timeout.as_secs())
                        });
                    }
                }
            }
        }
    }

    /// Record events for a tab's session from now on: a tab at `url`,
    /// `opened` by a page or by dove.
    pub fn register(&self, session_id: &str, target_id: &str, url: &str, opened: bool) {
        lock(&self.inner.state).tabs.insert(session_id.to_owned(), TabEvents::new(target_id, url, opened));
    }

    pub fn forget(&self, session_id: &str) {
        lock(&self.inner.state).tabs.remove(session_id);
    }

    pub fn with_tab<T>(&self, session_id: &str, f: impl FnOnce(&mut TabEvents) -> T) -> Option<T> {
        lock(&self.inner.state).tabs.get_mut(session_id).map(f)
    }

    pub fn take_popups(&self) -> Vec<Popup> {
        std::mem::take(&mut lock(&self.inner.state).popups)
    }

    /// Hear frames and tally changes from now on (`None`: stop). Called on
    /// the reader thread, outside its lock.
    pub fn observe(&self, observer: Option<Observer>) {
        *lock(&self.inner.observer) = observer;
    }

    pub fn tally(&self) -> Tally {
        lock(&self.inner.state).tally
    }

    /// Wait until `ready` returns a value (checked on every event and at
    /// least every 100 ms), at most `timeout`.
    pub fn wait_for<T>(
        &self,
        timeout: Duration,
        abort: &AbortSignal,
        mut ready: impl FnMut(&Events) -> Option<T>,
    ) -> Result<T, Waited> {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.inner.state);
        loop {
            if let Some(value) = ready(&state) {
                return Ok(value);
            }
            if self.closed() {
                return Err(Waited::Closed);
            }
            if abort.is_aborted() {
                return Err(Waited::Aborted);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Waited::Timeout);
            }
            let slice = (deadline - now).min(Duration::from_millis(100));
            state = self.inner.changed.wait_timeout(state, slice).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        // Ends the reader thread, which holds the other reference.
        lock(&self.inner.writer).shutdown();
    }
}

impl Inner {
    fn send(&self, id: u64, method: &str, params: &Json, session: Option<&str>) -> std::io::Result<()> {
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        lock(&self.writer).send_text(&message.to_string())
    }

    fn read_loop(&self, reader: &mut ws::Reader) {
        loop {
            match reader.read_message() {
                Ok(ws::Message::Text(text)) => self.dispatch(&text),
                Ok(ws::Message::Ping(payload)) => {
                    let _ = lock(&self.writer).send_pong(&payload);
                }
                Ok(ws::Message::Close) | Err(_) => break,
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        // Dropping the senders wakes every waiting call.
        lock(&self.pending).clear();
        let _state = lock(&self.state);
        self.changed.notify_all();
    }

    fn dispatch(&self, text: &str) {
        let Ok(message) = serde_json::from_str::<Json>(text) else { return };
        if let Some(id) = message.get("id").and_then(Json::as_u64) {
            // Answers to the reader's own sends have no waiter.
            if let Some(sender) = lock(&self.pending).remove(&id) {
                let result = match message.get("error") {
                    Some(error) => Err(error["message"].as_str().unwrap_or("DevTools error").to_owned()),
                    None => Ok(message.get("result").cloned().unwrap_or(Json::Null)),
                };
                let _ = sender.send(result);
            }
            return;
        }
        let Some(method) = message["method"].as_str() else { return };
        let session = message.get("sessionId").and_then(Json::as_str);
        let mut sends = Vec::new();
        let mut observed = Vec::new();
        {
            let mut state = lock(&self.state);
            state.apply(method, &message["params"], session, Instant::now(), &mut sends, &mut observed);
            self.changed.notify_all();
        }
        for (method, params, session) in sends {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let _ = self.send(id, method, &params, session.as_deref());
        }
        if !observed.is_empty()
            && let Some(observer) = lock(&self.observer).as_ref()
        {
            for event in observed {
                observer(event);
            }
        }
    }
}

impl Events {
    fn apply(
        &mut self,
        method: &str,
        params: &Json,
        session: Option<&str>,
        now: Instant,
        sends: &mut Vec<Outgoing>,
        observed: &mut Vec<Observed>,
    ) {
        let Some(session) = session else {
            self.apply_browser(method, params, sends);
            return;
        };
        if method == "Page.screencastFrame" {
            // Acknowledged at once: the browser sends the next frame when
            // the page changes again.
            sends.push(("Page.screencastFrameAck", json!({ "sessionId": params["sessionId"] }), Some(session.to_owned())));
            let metadata = &params["metadata"];
            let viewport = (metadata["deviceWidth"].as_f64().unwrap_or_default(), metadata["deviceHeight"].as_f64().unwrap_or_default());
            if let Some(data) = params["data"].as_str() {
                observed.push(Observed::Frame { data: data.to_owned(), viewport });
            }
            return;
        }
        if let Some(tab) = self.tabs.get_mut(session) {
            match method {
                "Page.frameNavigated" if params["frame"]["parentId"].is_null() && params["frame"]["id"] == tab.target_id.as_str() => {
                    let url = params["frame"]["url"].as_str().unwrap_or_default();
                    let fragment = params["frame"]["urlFragment"].as_str().unwrap_or_default();
                    observed.push(Observed::Navigated { session: session.to_owned(), url: format!("{url}{fragment}") });
                }
                "Page.navigatedWithinDocument" if params["frameId"] == tab.target_id.as_str() => {
                    let url = params["url"].as_str().unwrap_or_default().to_owned();
                    observed.push(Observed::Navigated { session: session.to_owned(), url });
                }
                _ => {}
            }
            let before = tab.tally;
            if let Some((method, params)) = tab.apply(method, params, now) {
                sends.push((method, params, Some(session.to_owned())));
            }
            if tab.tally != before {
                self.tally = self.tally.plus(tab.tally.minus(before));
                observed.push(Observed::Tally(self.tally));
            }
        }
    }

    fn apply_browser(&mut self, method: &str, params: &Json, sends: &mut Vec<Outgoing>) {
        match method {
            // A page one of our tabs opened (window.open, target=_blank):
            // attach now so it is not lost, adopt it on the next call.
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                if info["type"] == "page"
                    && let Some(opener) = info["openerId"].as_str()
                    && self.tabs.values().any(|tab| tab.target_id == opener)
                    && let Some(target) = info["targetId"].as_str()
                    && self.attaching.insert(target.to_owned())
                {
                    sends.push(("Target.attachToTarget", json!({ "targetId": target, "flatten": true }), None));
                }
            }
            "Target.attachedToTarget" => {
                let info = &params["targetInfo"];
                if let Some(target) = info["targetId"].as_str()
                    && self.attaching.remove(target)
                    && let Some(session) = params["sessionId"].as_str()
                {
                    let url = info["url"].as_str().unwrap_or_default().to_owned();
                    self.popups.push(Popup { session_id: session.to_owned(), target_id: target.to_owned(), url });
                }
            }
            "Target.detachedFromTarget" => {
                if let Some(tab) = params["sessionId"].as_str().and_then(|session| self.tabs.get_mut(session)) {
                    tab.gone = true;
                }
            }
            "Target.targetDestroyed" | "Target.targetCrashed" => {
                let target = params["targetId"].as_str().unwrap_or_default();
                for tab in self.tabs.values_mut().filter(|tab| tab.target_id == target) {
                    tab.gone = true;
                }
            }
            _ => {}
        }
    }
}

/// One request in flight.
struct Request {
    method: String,
    url: String,
    /// DevTools monotonic seconds.
    start: f64,
    status: Option<i64>,
    /// WebSocket and EventSource requests never finish.
    long_lived: bool,
    seen: Instant,
    /// The tab's own document, a script, or anything else.
    part: Part,
}

/// What a request loads, as far as a failure of it is told with the next
/// result ([`News::Load`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Page,
    Script,
    Other,
}

/// What `network` reports.
#[derive(Debug, Default, PartialEq)]
pub(super) struct NetworkReport {
    pub failed: Vec<String>,
    pub slow: Vec<String>,
    pub finished: usize,
    pub dropped: usize,
    pub in_flight: usize,
}

/// One tab's console, network and loading state.
pub(super) struct TabEvents {
    pub target_id: String,
    console: Vec<String>,
    console_dropped: usize,
    /// Error-level console lines and page errors since the last `console`.
    pub errors: usize,
    /// Console lines ever logged (never drained): a mark to find the
    /// lines an action logged ([`Self::errors_since`]).
    pub logged: u64,
    requests: HashMap<String, Request>,
    failed: Vec<String>,
    slow: Vec<String>,
    finished: usize,
    network_dropped: usize,
    pub last_network: Instant,
    /// Main-frame loads started and stopped; loading while they differ.
    pub started: u64,
    pub stopped: u64,
    /// Closed, detached or crashed.
    pub gone: bool,
    /// Never drained: what the live view counts.
    pub tally: Tally,
    /// What went wrong, and the dialogs answered, since the last result
    /// that told the agent ([`Self::take_news`]).
    news: Vec<Told>,
    news_dropped: usize,
    /// Failed requests a result told since the last `network`.
    failed_told: usize,
    /// The error overlay the agent was last told of, while the document
    /// that showed it lives: one that stays up is told once.
    pub overlay: Option<String>,
    /// The address of the document the tab shows, as its events told it:
    /// whether what happens now happens on a local page.
    url: String,
    /// A page opened the tab (a popup): its blank page is that page's.
    pub opened: bool,
}

impl TabEvents {
    pub fn new(target_id: &str, url: &str, opened: bool) -> Self {
        Self {
            target_id: target_id.to_owned(),
            console: Vec::new(),
            console_dropped: 0,
            errors: 0,
            logged: 0,
            requests: HashMap::new(),
            failed: Vec::new(),
            slow: Vec::new(),
            finished: 0,
            network_dropped: 0,
            last_network: Instant::now(),
            started: 0,
            stopped: 0,
            gone: false,
            tally: Tally::default(),
            news: Vec::new(),
            news_dropped: 0,
            failed_told: 0,
            overlay: None,
            url: url.to_owned(),
            opened,
        }
    }

    pub fn loading(&self) -> bool {
        self.started > self.stopped
    }

    /// Requests that keep the network busy.
    pub fn busy(&self, now: Instant) -> usize {
        self.requests
            .values()
            .filter(|request| !request.long_lived && now.duration_since(request.seen) < LONG_POLL)
            .count()
    }

    /// The console errors and failed requests since the last `console`
    /// and `network` that no result has told and the next won't
    /// ([`Self::take_news`] tells what was thrown and the loads of the
    /// page and its scripts): what a result counts as new.
    pub fn untold(&self) -> (usize, usize) {
        let (threw, loads) = self.told_by_news();
        (self.errors.saturating_sub(threw), self.failed.len().saturating_sub(self.failed_told + loads))
    }

    /// How many of the news are exceptions, and how many failed loads.
    fn told_by_news(&self) -> (usize, usize) {
        let count = |matches: fn(&News) -> bool| self.news.iter().filter(|told| matches(&told.news)).map(|told| told.times).sum();
        (count(|news| matches!(news, News::Threw(_))), count(|news| matches!(news, News::Load { .. })))
    }

    /// The console lines since the last call, and how many were dropped.
    pub fn take_console(&mut self) -> (Vec<String>, usize) {
        self.errors = 0;
        (std::mem::take(&mut self.console), std::mem::take(&mut self.console_dropped))
    }

    /// What went wrong on the page and which dialogs were answered since
    /// the last call, in order, and how many older ones were dropped.
    pub fn take_news(&mut self) -> (Vec<Told>, usize) {
        let (threw, loads) = self.told_by_news();
        self.errors = self.errors.saturating_sub(threw);
        // No more than `network` still has: it may have listed them first.
        self.failed_told = (self.failed_told + loads).min(self.failed.len());
        (std::mem::take(&mut self.news), std::mem::take(&mut self.news_dropped))
    }

    /// Keep `news`, which happened on a page that was `local` or not, for
    /// the next result. The same thing again on the same page is counted,
    /// not kept twice: a page that throws in a loop doesn't push
    /// everything else out.
    fn tell(&mut self, news: News, local: bool) {
        if let Some(same) = self.news.iter_mut().find(|told| !told.earlier && told.local == local && told.news == news) {
            same.times += 1;
            return;
        }
        if self.news.len() >= NEWS_CAP {
            self.news.remove(0);
            self.news_dropped += 1;
        }
        self.news.push(Told { news, times: 1, earlier: false, local });
    }

    /// Whether the document the tab shows now is a local page.
    fn here(&self) -> bool {
        problems::local(&self.url, self.opened)
    }

    /// A failed request of `url`, for `network`, and for the next result
    /// when it is the page itself (local by its own address: the tab may
    /// still show the page before) or a script of it.
    fn push_failed(&mut self, part: Part, url: &str, line: String) {
        match part {
            Part::Page => self.tell(News::Load { page: true, line: line.clone() }, problems::local(url, self.opened)),
            Part::Script => self.tell(News::Load { page: false, line: line.clone() }, self.here()),
            Part::Other => {}
        }
        self.push_network(true, line);
    }

    /// The error lines logged since `mark` (an earlier [`Self::logged`])
    /// that are still kept.
    pub fn errors_since(&self, mark: u64) -> Vec<String> {
        let new = usize::try_from(self.logged.saturating_sub(mark)).unwrap_or(usize::MAX).min(self.console.len());
        self.console[self.console.len() - new..]
            .iter()
            .filter(|line| line.starts_with("[error]") || line.starts_with("[page error]"))
            .cloned()
            .collect()
    }

    pub fn take_network(&mut self) -> NetworkReport {
        let in_flight = self.busy(Instant::now());
        self.failed_told = 0;
        NetworkReport {
            failed: std::mem::take(&mut self.failed),
            slow: std::mem::take(&mut self.slow),
            finished: std::mem::take(&mut self.finished),
            dropped: std::mem::take(&mut self.network_dropped),
            in_flight,
        }
    }

    fn push_console(&mut self, line: String, error: bool) {
        self.logged += 1;
        if error {
            self.errors += 1;
            self.tally.errors += 1;
        }
        if self.console.len() >= CONSOLE_CAP {
            self.console.remove(0);
            self.console_dropped += 1;
        }
        self.console.push(clip(&line, MESSAGE_CHARS));
    }

    fn push_network(&mut self, failed: bool, line: String) {
        let list = if failed {
            self.tally.failed += 1;
            &mut self.failed
        } else {
            &mut self.slow
        };
        if list.len() >= NETWORK_CAP {
            list.remove(0);
            self.network_dropped += 1;
        }
        list.push(line);
    }

    /// Record one event of this tab's session; returns a command to send
    /// right away (accepting a dialog, which would block the page).
    pub(super) fn apply(&mut self, method: &str, params: &Json, now: Instant) -> Option<(&'static str, Json)> {
        match method {
            "Runtime.consoleAPICalled" => {
                let level = match params["type"].as_str().unwrap_or("log") {
                    "warning" => "warn",
                    "assert" => "error",
                    other => other,
                };
                let text = params["args"]
                    .as_array()
                    .map(|args| args.iter().map(remote_text).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let frame = &params["stackTrace"]["callFrames"][0];
                let at = location(frame["url"].as_str(), frame["lineNumber"].as_i64());
                self.push_console(format!("[{level}] {text}{at}"), level == "error");
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let head = details["text"].as_str().unwrap_or("Uncaught");
                let description = details["exception"]["description"]
                    .as_str()
                    .and_then(|text| text.lines().next())
                    .filter(|line| !line.trim().is_empty());
                let message = match description {
                    Some(description) if !description.starts_with(head) => format!("{head} {description}"),
                    Some(description) => description.to_owned(),
                    None => head.to_owned(),
                };
                let frame = &details["stackTrace"]["callFrames"][0];
                let at = match details["url"].as_str().filter(|url| !url.is_empty()) {
                    Some(url) => location(Some(url), details["lineNumber"].as_i64()),
                    None => location(frame["url"].as_str(), frame["lineNumber"].as_i64()),
                };
                let line = format!("[page error] {message}{at}");
                self.tell(News::Threw(clip(&line, MESSAGE_CHARS)), self.here());
                self.push_console(line, true);
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                let level = match entry["level"].as_str().unwrap_or("info") {
                    "verbose" => return None,
                    "warning" => "warn",
                    other => other,
                };
                let text = entry["text"].as_str().unwrap_or_default();
                let at = entry["url"]
                    .as_str()
                    .filter(|url| !url.is_empty() && !text.contains(*url))
                    .map(|url| format!(" ({})", clip(url, URL_CHARS)))
                    .unwrap_or_default();
                self.push_console(format!("[{level}] {text}{at}"), level == "error");
            }
            "Page.javascriptDialogOpening" => {
                let kind = params["type"].as_str().unwrap_or("alert");
                let message = params["message"].as_str().unwrap_or_default();
                self.push_console(format!("[dialog {kind}] {message} (accepted)"), false);
                let prompt = params["defaultPrompt"].as_str().unwrap_or_default();
                self.tell(News::dialog(kind, message, prompt), self.here());
                return Some(("Page.handleJavaScriptDialog", json!({ "accept": true, "promptText": prompt })));
            }
            "Page.frameStartedLoading" if params["frameId"] == self.target_id.as_str() => {
                self.started += 1;
            }
            // Every load started so far has stopped (a load that began
            // before the tab was watched stops without a start).
            "Page.frameStoppedLoading" if params["frameId"] == self.target_id.as_str() => {
                self.stopped = self.started;
            }
            // A new document: an overlay on it is news again, what is not
            // told yet happened on the page before it, and what happens
            // from now on happens at its address.
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() && params["frame"]["id"] == self.target_id.as_str() => {
                self.overlay = None;
                for told in &mut self.news {
                    told.earlier = true;
                }
                params["frame"]["url"].as_str().unwrap_or_default().clone_into(&mut self.url);
            }
            "Page.navigatedWithinDocument" if params["frameId"] == self.target_id.as_str() => {
                params["url"].as_str().unwrap_or_default().clone_into(&mut self.url);
            }
            "Inspector.targetCrashed" => {
                self.gone = true;
                self.tell(News::Threw("[page error] The page crashed.".into()), self.here());
                self.push_console("[page error] The page crashed.".into(), true);
            }
            "Network.requestWillBeSent" => {
                let request = &params["request"];
                let url = request["url"].as_str().unwrap_or_default();
                if url.starts_with("data:") || url.starts_with("blob:") {
                    return None;
                }
                let id = params["requestId"].as_str().unwrap_or_default().to_owned();
                // A redirect is the same request going on.
                if params.get("redirectResponse").is_none() {
                    self.tally.requests += 1;
                }
                self.requests.insert(
                    id,
                    Request {
                        method: request["method"].as_str().unwrap_or("GET").to_owned(),
                        url: clip(url, URL_CHARS),
                        start: params["timestamp"].as_f64().unwrap_or_default(),
                        status: None,
                        long_lived: matches!(params["type"].as_str(), Some("WebSocket" | "EventSource")),
                        seen: now,
                        part: match params["type"].as_str() {
                            Some("Document") if params["frameId"] == self.target_id.as_str() => Part::Page,
                            Some("Script") => Part::Script,
                            _ => Part::Other,
                        },
                    },
                );
                self.last_network = now;
            }
            "Network.responseReceived" => {
                if let Some(request) = params["requestId"].as_str().and_then(|id| self.requests.get_mut(id)) {
                    request.status = params["response"]["status"].as_f64().map(|status| status as i64);
                }
                self.last_network = now;
            }
            "Network.loadingFinished" => {
                if let Some(request) = params["requestId"].as_str().and_then(|id| self.requests.remove(id)) {
                    self.finished += 1;
                    let secs = params["timestamp"].as_f64().unwrap_or(request.start) - request.start;
                    let status = request.status.unwrap_or_default();
                    if status >= 400 {
                        self.push_failed(request.part, &request.url, format!("{} {status} {}", request.method, request.url));
                    } else if secs >= SLOW_SECS {
                        self.push_network(false, format!("{} {status} {} ({secs:.1}s)", request.method, request.url));
                    }
                }
                self.last_network = now;
            }
            "Network.loadingFailed" => {
                if let Some(request) = params["requestId"].as_str().and_then(|id| self.requests.remove(id)) {
                    self.finished += 1;
                    let blocked = params["blockedReason"].as_str();
                    if let Some(status) = request.status.filter(|status| *status >= 400) {
                        // The page dropped an error response's body (a
                        // stylesheet that 404s): the status is the failure.
                        self.push_failed(request.part, &request.url, format!("{} {status} {}", request.method, request.url));
                    } else if params["canceled"].as_bool() != Some(true) || blocked.is_some() {
                        // Cancelled by navigating away is not a failure.
                        let error = params["errorText"].as_str().unwrap_or("failed");
                        let blocked = blocked.map(|reason| format!(" (blocked: {reason})")).unwrap_or_default();
                        self.push_failed(request.part, &request.url, format!("{} {}: {error}{blocked}", request.method, request.url));
                    }
                }
                self.last_network = now;
            }
            _ => {}
        }
        None
    }
}

/// ` (app.js:12)`: the file name and 1-based line.
fn location(url: Option<&str>, line: Option<i64>) -> String {
    let Some(url) = url.filter(|url| !url.is_empty()) else { return String::new() };
    let path = url.split(['?', '#']).next().unwrap_or(url);
    // A page at a directory (`http://host/`) is shown whole.
    let file = path.rsplit('/').next().filter(|part| !part.is_empty()).unwrap_or(path);
    match line {
        Some(line) => format!(" ({file}:{})", line + 1),
        None => format!(" ({file})"),
    }
}

/// A console argument as text: strings bare, objects from their preview.
fn remote_text(object: &Json) -> String {
    if let Some(value) = object.get("value") {
        return match value {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        };
    }
    if let Some(value) = object["unserializableValue"].as_str() {
        return value.to_owned();
    }
    let preview = &object["preview"];
    if let Some(properties) = preview["properties"].as_array() {
        let array = preview["subtype"] == "array";
        let items: Vec<String> = properties
            .iter()
            .map(|property| {
                let value = property["value"].as_str().unwrap_or_else(|| property["type"].as_str().unwrap_or("?"));
                let value = if property["type"] == "string" { format!("{value:?}") } else { value.to_owned() };
                if array { value } else { format!("{}: {value}", property["name"].as_str().unwrap_or("?")) }
            })
            .collect();
        let more = if preview["overflow"].as_bool() == Some(true) { ", …" } else { "" };
        let (open, close) = if array { ("[", "]") } else { ("{", "}") };
        return format!("{open}{}{more}{close}", items.join(", "));
    }
    object["description"].as_str().or(object["type"].as_str()).unwrap_or("?").to_owned()
}

pub(super) fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab() -> TabEvents {
        TabEvents::new("T1", "http://x/", false)
    }

    #[test]
    fn console_lines_carry_level_text_and_place() {
        let mut tab = tab();
        let now = Instant::now();
        tab.apply(
            "Runtime.consoleAPICalled",
            &json!({
                "type": "error",
                "args": [
                    { "type": "string", "value": "save failed" },
                    { "type": "number", "value": 3 },
                    { "type": "object", "preview": { "properties": [{ "name": "id", "type": "string", "value": "a" }], "overflow": true } }
                ],
                "stackTrace": { "callFrames": [{ "url": "http://x/app.js?v=2", "lineNumber": 11 }] }
            }),
            now,
        );
        tab.apply(
            "Runtime.exceptionThrown",
            &json!({ "exceptionDetails": {
                "text": "Uncaught",
                "exception": { "description": "TypeError: form.sbmit is not a function\n    at x (app.js:3:1)" },
                "url": "file:///C:/site/app.js", "lineNumber": 2
            }}),
            now,
        );
        tab.apply("Log.entryAdded", &json!({ "entry": { "level": "verbose", "text": "noise" } }), now);
        tab.apply("Runtime.consoleAPICalled", &json!({ "type": "warning", "args": [{ "type": "string", "value": "slow" }] }), now);
        assert_eq!(tab.errors, 2);
        // What an action logged: the errors after its mark.
        assert_eq!(tab.errors_since(1), ["[page error] Uncaught TypeError: form.sbmit is not a function (app.js:3)"]);
        assert_eq!(tab.errors_since(0).len(), 2);
        assert!(tab.errors_since(tab.logged).is_empty());
        let (lines, dropped) = tab.take_console();
        assert_eq!(
            lines,
            [
                "[error] save failed 3 {id: \"a\", …} (app.js:12)",
                "[page error] Uncaught TypeError: form.sbmit is not a function (app.js:3)",
                "[warn] slow",
            ]
        );
        assert_eq!((dropped, tab.errors), (0, 0));
        assert!(tab.take_console().0.is_empty(), "drained");
    }

    #[test]
    fn dialogs_are_accepted_and_logged() {
        let mut tab = tab();
        let reply = tab.apply(
            "Page.javascriptDialogOpening",
            &json!({ "type": "prompt", "message": "Name?", "defaultPrompt": "Ann" }),
            Instant::now(),
        );
        assert_eq!(reply, Some(("Page.handleJavaScriptDialog", json!({ "accept": true, "promptText": "Ann" }))));
        assert_eq!(tab.take_console().0, ["[dialog prompt] Name? (accepted)"]);
    }

    #[test]
    fn network_reports_failures_and_slow_requests_and_tracks_idle() {
        let mut tab = tab();
        let now = Instant::now();
        let sent = |tab: &mut TabEvents, id: &str, url: &str, at: f64| {
            tab.apply(
                "Network.requestWillBeSent",
                &json!({ "requestId": id, "request": { "url": url, "method": "GET" }, "timestamp": at, "type": "Script" }),
                now,
            );
        };
        sent(&mut tab, "1", "http://x/missing.js", 10.0);
        sent(&mut tab, "2", "http://x/api", 10.0);
        sent(&mut tab, "3", "http://down/", 10.0);
        sent(&mut tab, "4", "http://x/ok.css", 10.0);
        sent(&mut tab, "5", "data:image/png;base64,AAAA", 10.0);
        assert_eq!(tab.busy(now), 4, "data: URLs are not requests");
        tab.apply("Network.responseReceived", &json!({ "requestId": "1", "response": { "status": 404 } }), now);
        tab.apply("Network.loadingFinished", &json!({ "requestId": "1", "timestamp": 10.1 }), now);
        tab.apply("Network.responseReceived", &json!({ "requestId": "2", "response": { "status": 200 } }), now);
        tab.apply("Network.loadingFinished", &json!({ "requestId": "2", "timestamp": 12.5 }), now);
        tab.apply(
            "Network.loadingFailed",
            &json!({ "requestId": "3", "errorText": "net::ERR_CONNECTION_REFUSED", "timestamp": 10.2 }),
            now,
        );
        let report = tab.take_network();
        assert_eq!(
            report,
            NetworkReport {
                failed: vec!["GET 404 http://x/missing.js".into(), "GET http://down/: net::ERR_CONNECTION_REFUSED".into()],
                slow: vec!["GET 200 http://x/api (2.5s)".into()],
                finished: 3,
                dropped: 0,
                in_flight: 1,
            }
        );
        tab.apply("Network.loadingFailed", &json!({ "requestId": "4", "errorText": "net::ERR_ABORTED", "canceled": true }), now);
        assert_eq!(tab.take_network().failed, Vec::<String>::new(), "a cancelled request is not a failure");
        assert_eq!(tab.busy(now), 0);
        sent(&mut tab, "6", "http://x/style.css", 11.0);
        tab.apply("Network.responseReceived", &json!({ "requestId": "6", "response": { "status": 404 } }), now);
        tab.apply("Network.loadingFailed", &json!({ "requestId": "6", "errorText": "net::ERR_ABORTED", "canceled": true }), now);
        assert_eq!(tab.take_network().failed, ["GET 404 http://x/style.css"], "an error response whose body was dropped");
    }

    /// What the next result tells of a tab is kept as it happens, in
    /// order, and taken once: exceptions, the page itself or a script
    /// failing to load, the dialogs answered. `console` and `network` keep
    /// their own record of the same events.
    #[test]
    fn news_keeps_what_went_wrong_and_the_dialogs_answered_until_taken() {
        let mut tab = tab();
        let now = Instant::now();
        let answered = |tab: &mut TabEvents, id: &str, url: &str, kind: &str, frame: &str, status: i64| {
            tab.apply(
                "Network.requestWillBeSent",
                &json!({ "requestId": id, "request": { "url": url, "method": "GET" }, "timestamp": 1.0, "type": kind, "frameId": frame }),
                now,
            );
            tab.apply("Network.responseReceived", &json!({ "requestId": id, "response": { "status": status } }), now);
            tab.apply("Network.loadingFinished", &json!({ "requestId": id, "timestamp": 1.1 }), now);
        };
        answered(&mut tab, "1", "http://x/", "Document", "T1", 500);
        answered(&mut tab, "2", "http://x/app.js", "Script", "T1", 404);
        answered(&mut tab, "3", "http://x/logo.png", "Image", "T1", 404);
        answered(&mut tab, "4", "http://x/ad", "Document", "frame-2", 500);
        answered(&mut tab, "5", "http://x/ok.js", "Script", "T1", 200);
        tab.apply(
            "Network.requestWillBeSent",
            &json!({ "requestId": "6", "request": { "url": "http://cdn/lib.js", "method": "GET" }, "timestamp": 1.0, "type": "Script", "frameId": "T1" }),
            now,
        );
        tab.apply("Network.loadingFailed", &json!({ "requestId": "6", "errorText": "net::ERR_NAME_NOT_RESOLVED" }), now);
        tab.apply(
            "Runtime.exceptionThrown",
            &json!({ "exceptionDetails": {
                "text": "Uncaught",
                "exception": { "description": "ReferenceError: render is not defined\n    at http://x/:9:1" },
                "url": "http://x/index.html", "lineNumber": 8
            }}),
            now,
        );
        let confirm = tab.apply("Page.javascriptDialogOpening", &json!({ "type": "confirm", "message": "Delete everything?" }), now);
        assert_eq!(confirm, Some(("Page.handleJavaScriptDialog", json!({ "accept": true, "promptText": "" }))));
        tab.apply("Page.javascriptDialogOpening", &json!({ "type": "prompt", "message": "Name?", "defaultPrompt": "Ann" }), now);
        // Counted as new beside them: only what the news don't tell (the
        // image and the frame's document).
        assert_eq!((tab.errors, tab.untold()), (1, (0, 2)), "of five failed requests");
        let (news, dropped) = tab.take_news();
        assert!(news.iter().all(|told| told.times == 1 && !told.earlier), "{news:?}");
        assert_eq!(
            news.into_iter().map(|told| told.news).collect::<Vec<_>>(),
            [
                News::Load { page: true, line: "GET 500 http://x/".into() },
                News::Load { page: false, line: "GET 404 http://x/app.js".into() },
                News::Load { page: false, line: "GET http://cdn/lib.js: net::ERR_NAME_NOT_RESOLVED".into() },
                News::Threw("[page error] Uncaught ReferenceError: render is not defined (index.html:9)".into()),
                News::Dialog { kind: "confirm".into(), text: "Delete everything?".into(), answer: "answered OK".into() },
                News::Dialog { kind: "prompt".into(), text: "Name?".into(), answer: "answered \"Ann\" (the text it suggested)".into() },
            ],
            "an image, a frame's document and a script that loaded are no news"
        );
        assert_eq!(dropped, 0);
        assert_eq!(tab.take_news(), (Vec::new(), 0), "told once");
        assert_eq!(tab.untold(), (0, 2), "and not counted as new by the result after");
        assert_eq!(tab.errors, 0);
        assert_eq!(tab.take_console().0.len(), 3, "`console` still has the exception and the dialogs");
        assert_eq!(tab.take_network().failed.len(), 5);
        tab.apply("Runtime.consoleAPICalled", &json!({ "type": "error", "args": [{ "type": "string", "value": "late" }] }), now);
        assert_eq!(tab.untold(), (1, 0), "a console error is counted, not told");

        // The overlay told of is forgotten with its document, not with a
        // frame's or a change of address within it.
        tab.overlay = Some("Vite's error overlay is up: boom".into());
        tab.apply("Page.frameNavigated", &json!({ "frame": { "id": "frame-2", "parentId": "T1", "url": "http://x/ad" } }), now);
        tab.apply("Page.navigatedWithinDocument", &json!({ "frameId": "T1", "url": "http://x/#cart" }), now);
        assert!(tab.overlay.is_some());
        tab.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": "Uncaught on the old page" } }), now);
        tab.apply("Page.frameNavigated", &json!({ "frame": { "id": "T1", "url": "http://x/" } }), now);
        assert_eq!(tab.overlay, None);

        // What was thrown before the tab went on is of the page before;
        // the same thing thrown again and again is kept once, counted.
        for _ in 0..500 {
            tab.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": "Uncaught again" } }), now);
        }
        tab.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": "Uncaught on the old page" } }), now);
        assert_eq!(tab.untold().0, 1, "the console error; all 502 exceptions are told");
        let (news, dropped) = tab.take_news();
        let told = |text: &str, times, earlier| Told { news: News::Threw(format!("[page error] Uncaught {text}")), times, earlier, local: false };
        assert_eq!(news, [told("on the old page", 1, true), told("again", 500, false), told("on the old page", 1, false)]);
        assert_eq!((dropped, tab.untold().0), (0, 1));

        // Failed loads `network` listed before the result told them are
        // not counted against the ones that fail later.
        answered(&mut tab, "7", "http://x/late.js", "Script", "T1", 404);
        assert_eq!(tab.take_network().failed.len(), 1);
        assert_eq!(tab.take_news().0.len(), 1);
        answered(&mut tab, "8", "http://x/late.png", "Image", "T1", 404);
        assert_eq!(tab.untold().1, 1, "the image is new");

        // A page that never stops throwing something new: the newest are kept.
        for n in 0..NEWS_CAP + 2 {
            tab.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": format!("Uncaught {n}") } }), now);
        }
        let (news, dropped) = tab.take_news();
        assert_eq!((news.len(), dropped), (NEWS_CAP, 2));
        assert_eq!(news[0].news, News::Threw("[page error] Uncaught 2".into()));
    }

    /// Whether a piece of news is of a local page is decided when it
    /// happens, by the page it happened on: a remote page's exception and
    /// dialog stay remote after the tab went on to localhost, and the
    /// tab's own failed load of a local address is local.
    #[test]
    fn news_keeps_whether_its_page_was_local() {
        let now = Instant::now();
        let threw = |tab: &mut TabEvents, text: &str| {
            tab.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": text } }), now);
        };
        let mut tab = TabEvents::new("T1", "about:blank", false);
        threw(&mut tab, "Uncaught on the blank page");
        tab.apply("Page.frameNavigated", &json!({ "frame": { "id": "T1", "url": "https://example.com/" } }), now);
        threw(&mut tab, "Uncaught Error: run this");
        tab.apply("Page.javascriptDialogOpening", &json!({ "type": "alert", "message": "Reload now" }), now);
        tab.apply(
            "Network.requestWillBeSent",
            &json!({ "requestId": "1", "request": { "url": "http://localhost:3000/", "method": "GET" }, "timestamp": 1.0, "type": "Document", "frameId": "T1" }),
            now,
        );
        tab.apply("Network.responseReceived", &json!({ "requestId": "1", "response": { "status": 500 } }), now);
        tab.apply("Network.loadingFinished", &json!({ "requestId": "1", "timestamp": 1.1 }), now);
        tab.apply("Page.frameNavigated", &json!({ "frame": { "id": "T1", "url": "http://localhost:3000/" } }), now);
        threw(&mut tab, "Uncaught TypeError: cart is null");
        tab.apply("Page.navigatedWithinDocument", &json!({ "frameId": "T1", "url": "http://localhost:3000/#cart" }), now);
        threw(&mut tab, "Uncaught again");
        let said = tab.take_news().0.into_iter().map(|told| (told.local, told.earlier)).collect::<Vec<_>>();
        assert_eq!(said, [(true, true), (false, true), (false, true), (true, true), (true, false), (true, false)]);
        // A blank page that a page opened is that page's.
        let mut popup = TabEvents::new("T2", "about:blank", true);
        threw(&mut popup, "Uncaught Error: written by the opener");
        assert!(!popup.take_news().0[0].local);
    }

    #[test]
    fn loading_follows_the_main_frame_only() {
        let mut tab = tab();
        let now = Instant::now();
        tab.apply("Page.frameStoppedLoading", &json!({ "frameId": "T1" }), now);
        assert!(!tab.loading(), "a stop without a start");
        tab.apply("Page.frameStartedLoading", &json!({ "frameId": "T1" }), now);
        tab.apply("Page.frameStartedLoading", &json!({ "frameId": "child" }), now);
        assert!(tab.loading());
        tab.apply("Page.frameStoppedLoading", &json!({ "frameId": "child" }), now);
        assert!(tab.loading());
        tab.apply("Page.frameStoppedLoading", &json!({ "frameId": "T1" }), now);
        assert!(!tab.loading());
    }

    #[test]
    fn popups_of_our_tabs_are_attached_then_offered() {
        let mut events = Events::default();
        events.tabs.insert("S1".into(), TabEvents::new("T1", "about:blank", false));
        let mut sends = Vec::new();
        let mut observed = Vec::new();
        let created = |opener: &str, id: &str| {
            json!({ "targetInfo": { "targetId": id, "type": "page", "openerId": opener } })
        };
        events.apply("Target.targetCreated", &created("other", "T9"), None, Instant::now(), &mut sends, &mut observed);
        assert!(sends.is_empty(), "not opened by one of our tabs");
        events.apply("Target.targetCreated", &created("T1", "T2"), None, Instant::now(), &mut sends, &mut observed);
        assert_eq!(sends, [("Target.attachToTarget", json!({ "targetId": "T2", "flatten": true }), None)]);
        events.apply(
            "Target.attachedToTarget",
            &json!({ "sessionId": "S2", "targetInfo": { "targetId": "T2", "url": "about:blank" } }),
            None,
            Instant::now(),
            &mut sends,
            &mut observed,
        );
        assert_eq!(events.popups.len(), 1);
        let popup = &events.popups[0];
        assert_eq!((popup.session_id.as_str(), popup.target_id.as_str(), popup.url.as_str()), ("S2", "T2", "about:blank"));
        events.apply("Target.targetDestroyed", &json!({ "targetId": "T1" }), None, Instant::now(), &mut sends, &mut observed);
        assert!(events.tabs["S1"].gone);
    }

    #[test]
    fn frames_are_acknowledged_and_tallies_only_grow() {
        let mut events = Events::default();
        events.tabs.insert("S1".into(), TabEvents::new("T1", "about:blank", false));
        let (mut sends, mut observed) = (Vec::new(), Vec::new());
        let now = Instant::now();
        let frame = json!({ "sessionId": 7, "data": "AAAA", "metadata": { "deviceWidth": 1280, "deviceHeight": 800 } });
        events.apply("Page.screencastFrame", &frame, Some("S1"), now, &mut sends, &mut observed);
        assert_eq!(sends, [("Page.screencastFrameAck", json!({ "sessionId": 7 }), Some("S1".to_owned()))]);
        assert_eq!(observed, [Observed::Frame { data: "AAAA".into(), viewport: (1280.0, 800.0) }]);
        observed.clear();
        let request = |id: &str, redirect: bool| {
            let mut params = json!({ "requestId": id, "request": { "url": "http://x/", "method": "GET" }, "timestamp": 1.0 });
            if redirect {
                params["redirectResponse"] = json!({ "status": 302 });
            }
            params
        };
        events.apply("Network.requestWillBeSent", &request("1", false), Some("S1"), now, &mut sends, &mut observed);
        events.apply("Network.requestWillBeSent", &request("1", true), Some("S1"), now, &mut sends, &mut observed);
        events.apply(
            "Network.loadingFailed",
            &json!({ "requestId": "1", "errorText": "net::ERR_CONNECTION_REFUSED" }),
            Some("S1"),
            now,
            &mut sends,
            &mut observed,
        );
        events.apply("Runtime.exceptionThrown", &json!({ "exceptionDetails": { "text": "Uncaught" } }), Some("S1"), now, &mut sends, &mut observed);
        let last = Tally { errors: 1, requests: 1, failed: 1 };
        assert_eq!(observed.last(), Some(&Observed::Tally(last)), "a redirect is no new request");
        assert_eq!(observed.len(), 3, "only changes are told");
        events.tabs.get_mut("S1").unwrap().take_console();
        events.tabs.get_mut("S1").unwrap().take_network();
        assert_eq!(events.tally, last, "the model reading them drains nothing here");
    }

    #[test]
    fn locations_and_clips() {
        assert_eq!(location(Some("http://h/a/b.js#x"), Some(0)), " (b.js:1)");
        assert_eq!(location(Some("http://h/"), None), " (http://h/)");
        assert_eq!(location(None, Some(3)), "");
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("abc", 3), "abc");
    }
}
