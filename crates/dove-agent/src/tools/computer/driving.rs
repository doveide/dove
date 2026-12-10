//! Who is driving input right now, process-wide: every `computer` op that
//! clicks, types, focuses or touches the clipboard holds a [`DriveGuard`]
//! for as long as it runs. The IDE watches it ([`watch`]) to show that an
//! agent is driving and offers Stop ([`stop`]), which makes every guard
//! held at that moment fail its next [`DriveGuard::check`]. Esc is that
//! Stop only while an op drives input ([`esc_stops`]): between ops it goes
//! wherever the user presses it.
//!
//! Before an agent first acts on a window, the op asks for a heads-up
//! ([`heads_up`]): while an IDE shows them ([`set_host`]) it waits for the
//! user's [`answer`] (Start now, the countdown, or Not now).

use std::{
    sync::{
        Arc, Condvar, LazyLock, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use dove_llm::AbortSignal;

pub use super::Rect;

/// The window an op acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Its handle, as `windows` lists it.
    pub id: isize,
    /// Its executable: `notepad.exe`.
    pub process: String,
    /// Its visible frame when the op began, physical screen pixels.
    pub bounds: Rect,
}

/// Where an op points, physical screen pixels, and how many clicks it has
/// made there so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub at: (i32, i32),
    pub clicks: u32,
}

/// An op driving input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Driving {
    /// The call's transcript item id (`ToolCall::id`), to find the session
    /// (or worker) it is in.
    pub item_id: String,
    /// The agent making the call: a Flock worker's name, `None` for the
    /// session's own agent.
    pub agent: Option<String>,
    /// `click`, `type`, … .
    pub op: &'static str,
    /// The window it acts on, by title (`the clipboard` for the clipboard).
    pub window: String,
    /// That window; `None` for the clipboard.
    pub target: Option<Target>,
    /// What it does, in words: `Click “Save”`.
    pub step: String,
    /// The steps the model said it is taking, this one first (may be empty).
    pub plan: Vec<String>,
    /// Where it points, once it does.
    pub pointer: Option<Pointer>,
}

/// An op waiting for the user before it first acts on a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadsUp {
    /// Given by [`heads_up`]; [`answer`] names it.
    pub id: u64,
    /// The call's transcript item id, as [`Driving::item_id`].
    pub item_id: String,
    /// The agent making the call: a Flock worker's name, `None` for the
    /// session's own agent.
    pub agent: Option<String>,
    /// The window's title.
    pub window: String,
    pub target: Target,
    /// The window's icon as a PNG, when it has one.
    pub icon: Option<Arc<[u8]>>,
    /// What the op does, in words.
    pub step: String,
    /// The steps the model said it is taking, this one first (may be empty).
    pub plan: Vec<String>,
}

/// What the user said to a heads-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Start now, or the countdown ran out.
    Start,
    /// Not now: the op fails.
    NotNow,
}

struct State {
    next: u64,
    active: Vec<(u64, Driving)>,
    heads_up: Vec<HeadsUp>,
    latest: Option<Driving>,
    answers: Vec<(u64, Result<(), &'static str>)>,
    watchers: Vec<smol::channel::Sender<()>>,
    /// The IDE wants Esc as Stop ([`esc_stops`]).
    esc_wanted: bool,
    /// The OS holds Esc as Stop now ([`esc_held`]).
    esc_held: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    next: 0,
    active: Vec::new(),
    heads_up: Vec::new(),
    latest: None,
    answers: Vec::new(),
    watchers: Vec::new(),
    esc_wanted: false,
    esc_held: false,
});
/// Bumped by [`stop`]; a guard taken before the bump is stopped.
static STOPS: AtomicU64 = AtomicU64::new(0);
/// An IDE shows heads-ups ([`set_host`]).
static HOST: AtomicBool = AtomicBool::new(false);
/// Signalled when a heads-up is answered.
static ANSWERED: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notify(state: &mut State) {
    state.watchers.retain(|watcher| watcher.try_send(()).is_ok() || !watcher.is_closed());
}

/// The ops driving input now, oldest first.
pub fn active() -> Vec<Driving> {
    state().active.iter().map(|(_, driving)| driving.clone()).collect()
}

/// A signal on every change of [`active`] or [`heads_ups`] (coalesced: one
/// pending at most).
pub fn watch() -> smol::channel::Receiver<()> {
    let (tx, rx) = smol::channel::bounded(1);
    state().watchers.push(tx);
    rx
}

/// Stop every op driving input now: each fails at its next step, and every
/// heads-up waiting fails as stopped.
pub fn stop() {
    STOPS.fetch_add(1, Ordering::SeqCst);
    let mut state = state();
    let waiting: Vec<u64> = state.heads_up.drain(..).map(|heads_up| heads_up.id).collect();
    state.answers.extend(waiting.into_iter().map(|id| (id, Err(STOPPED))));
    notify(&mut state);
    ANSWERED.notify_all();
}

/// Held by an op while it drives input.
pub struct DriveGuard<'a> {
    id: u64,
    stops: u64,
    abort: &'a AbortSignal,
}

/// Why driving ended early.
pub const STOPPED: &str = "The user pressed Stop: input driving was cancelled. Don't drive input again unless the user asks.";
/// A worker's result when the user stopped it while it drove input (Stop
/// or Esc), which ends its turn: what its lead reads.
pub const WORKER_STOPPED: &str = "Stopped by the user: they pressed Stop (or Esc) while this agent was driving the \
computer, which ended its turn there. Don't restart this computer work or hand it to another agent; tell the user where \
it stopped and let them say whether to go on (this agent can be resumed then).";
const ABORTED: &str = "Cancelled.";
/// What Not now tells the model.
pub const NOT_NOW: &str = "The user chose Not now on the heads-up: nothing was done on that window. Don't use the \
computer for this unless the user asks again.";
const UNANSWERED: &str = "Nobody answered the heads-up, so nothing was done on that window.";
/// How long an op waits for a heads-up to be answered at most (the IDE
/// answers when its countdown runs out, a few seconds after it shows).
const ANSWER_WAIT: Duration = Duration::from_secs(120);

impl<'a> DriveGuard<'a> {
    pub fn new(driving: Driving, abort: &'a AbortSignal) -> Self {
        let stops = STOPS.load(Ordering::SeqCst);
        let mut state = state();
        state.next += 1;
        let id = state.next;
        state.active.push((id, driving));
        hold_esc(&mut state);
        notify(&mut state);
        Self { id, stops, abort }
    }

    /// `Err` once the user pressed Stop or the turn was cancelled.
    pub fn check(&self) -> Result<(), String> {
        if STOPS.load(Ordering::SeqCst) != self.stops {
            return Err(STOPPED.to_owned());
        }
        if self.abort.is_aborted() {
            return Err(ABORTED.to_owned());
        }
        Ok(())
    }

    /// The op points at `at` (physical screen pixels) now and, with
    /// `click`, clicks there.
    pub fn point(&self, at: (i32, i32), click: bool) {
        let mut state = state();
        if let Some((_, driving)) = state.active.iter_mut().find(|(id, _)| *id == self.id) {
            let clicks = driving.pointer.map_or(0, |pointer| pointer.clicks) + u32::from(click);
            driving.pointer = Some(Pointer { at, clicks });
            let latest = driving.clone();
            state.latest = Some(latest);
            notify(&mut state);
        }
    }
}

/// The op that pointed last, with its pointer, also once it ended: a click
/// through an element's pattern takes milliseconds, so the IDE may only see
/// it after.
pub fn latest_pointer() -> Option<Driving> {
    state().latest.clone()
}

impl Drop for DriveGuard<'_> {
    fn drop(&mut self) {
        let mut state = state();
        state.active.retain(|(id, _)| *id != self.id);
        hold_esc(&mut state);
        notify(&mut state);
    }
}

/// Whether an IDE shows heads-ups: without one, [`heads_up`] lets every op
/// go at once.
pub fn set_host(on: bool) {
    HOST.store(on, Ordering::SeqCst);
    if !on {
        // Nobody will answer the ones waiting: let them go as they would
        // have without a host.
        let mut state = state();
        let waiting: Vec<u64> = state.heads_up.drain(..).map(|heads_up| heads_up.id).collect();
        state.answers.extend(waiting.into_iter().map(|id| (id, Ok(()))));
        notify(&mut state);
        ANSWERED.notify_all();
    }
}

/// The heads-ups waiting for the user, oldest first.
pub fn heads_ups() -> Vec<HeadsUp> {
    state().heads_up.clone()
}

/// The user's answer to heads-up `id` (ignored once it is gone).
pub fn answer(id: u64, answer: Answer) {
    let mut state = state();
    let Some(ix) = state.heads_up.iter().position(|heads_up| heads_up.id == id) else {
        return;
    };
    state.heads_up.remove(ix);
    state.answers.push((id, if answer == Answer::Start { Ok(()) } else { Err(NOT_NOW) }));
    notify(&mut state);
    ANSWERED.notify_all();
}

/// Show `request` (its `id` is given here) and wait for the user: `Ok` to
/// go on, `Err` with what to tell the model. Goes on at once when no IDE
/// shows heads-ups.
pub fn heads_up(request: HeadsUp, abort: &AbortSignal) -> Result<(), String> {
    if !HOST.load(Ordering::SeqCst) {
        return Ok(());
    }
    let mut state = state();
    state.next += 1;
    let id = state.next;
    state.heads_up.push(HeadsUp { id, ..request });
    notify(&mut state);
    let deadline = Instant::now() + ANSWER_WAIT;
    loop {
        if let Some(ix) = state.answers.iter().position(|(answered, _)| *answered == id) {
            let (_, answer) = state.answers.remove(ix);
            return answer.map_err(str::to_owned);
        }
        let now = Instant::now();
        if abort.is_aborted() || now >= deadline {
            state.heads_up.retain(|heads_up| heads_up.id != id);
            notify(&mut state);
            return Err(if abort.is_aborted() { ABORTED } else { UNANSWERED }.to_owned());
        }
        let wait = (deadline - now).min(Duration::from_millis(50));
        state = ANSWERED.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// Window `id`'s visible frame now (physical screen pixels), while it is
/// shown and not minimized.
pub fn window_frame(id: isize) -> Option<Rect> {
    dove_os::desktop::frame(id)
}

/// Signalled by every Esc while [`esc_stops`] is on (coalesced).
static PRESSES: LazyLock<smol::channel::Receiver<()>> = LazyLock::new(|| {
    let (pressed, presses) = smol::channel::bounded(1);
    dove_os::desktop::on_stop_key(move || {
        let _ = pressed.try_send(());
    });
    presses
});

/// While on, Esc pressed anywhere (a global hotkey) signals [`esc_presses`]
/// as long as an op drives input; the `key` op's own Esc goes through to
/// its window.
pub fn esc_stops(on: bool) {
    LazyLock::force(&PRESSES);
    let mut state = state();
    state.esc_wanted = on;
    hold_esc(&mut state);
}

/// Whether Esc stops the drive now: [`esc_stops`] is on and an op drives
/// input.
pub fn esc_held() -> bool {
    state().esc_held
}

/// Have the OS take Esc while it is wanted and an op drives input, and
/// only then: an Esc pressed after an op ended (into dove's own window, a
/// moment after an agent focused its game's) is the user's, for whatever
/// has the focus, never a Stop of that agent.
fn hold_esc(state: &mut State) {
    let hold = state.esc_wanted && !state.active.is_empty();
    if hold != state.esc_held {
        state.esc_held = hold;
        // Tests never take the machine's Esc.
        #[cfg(not(test))]
        dove_os::desktop::stop_key(hold);
    }
}

/// A signal for every Esc while [`esc_stops`] is on (coalesced).
pub fn esc_presses() -> smol::channel::Receiver<()> {
    PRESSES.clone()
}

#[cfg(test)]
mod tests {
    use std::sync::MutexGuard;

    use super::*;

    /// The state is process-wide: tests that need it alone take turns.
    fn alone() -> MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn driving(item_id: &str, op: &'static str) -> Driving {
        Driving {
            item_id: item_id.into(),
            agent: None,
            op,
            window: "Notepad".into(),
            target: Some(Target { id: 7, process: "notepad.exe".into(), bounds: Rect { x: 1, y: 2, w: 300, h: 200 } }),
            step: "Click “Save”".into(),
            plan: Vec::new(),
            pointer: None,
        }
    }

    fn request(item_id: &str) -> HeadsUp {
        HeadsUp {
            id: 0,
            item_id: item_id.into(),
            agent: None,
            window: "Notepad".into(),
            target: Target { id: 7, process: "notepad.exe".into(), bounds: Rect::default() },
            icon: None,
            step: "Click “Save”".into(),
            plan: vec!["Click “Save”".into()],
        }
    }

    #[test]
    fn guards_show_while_held_and_stop_fails_them() {
        let _alone = alone();
        let abort = AbortSignal::default();
        let changes = watch();
        let guard = DriveGuard::new(driving("call-drive-1", "type"), &abort);
        assert!(active().iter().any(|driving| driving.item_id == "call-drive-1" && driving.op == "type"));
        assert!(changes.try_recv().is_ok());
        assert_eq!(guard.check(), Ok(()));
        stop();
        assert_eq!(guard.check(), Err(STOPPED.to_owned()));
        // A guard taken after Stop drives again.
        let later = DriveGuard::new(driving("call-drive-2", "click"), &abort);
        assert_eq!(later.check(), Ok(()));
        drop(guard);
        drop(later);
        assert!(!active().iter().any(|driving| driving.item_id.starts_with("call-drive-")));
        abort.abort();
        assert_eq!(DriveGuard::new(driving("call-drive-3", "key"), &abort).check(), Err(ABORTED.to_owned()));
    }

    /// #357: a lead focused its game's window; 0.7 s later the user pressed
    /// Esc in dove, in another project, and the lead's turn was stopped.
    #[test]
    fn esc_stops_only_while_an_op_drives_input() {
        let _alone = alone();
        let abort = AbortSignal::default();
        esc_stops(true);
        assert!(!esc_held(), "the bar shows, nothing drives: Esc is the user's");
        let focus = DriveGuard::new(driving("call-esc-1", "focus"), &abort);
        assert!(esc_held(), "an op drives: Esc stops it");
        let typing = DriveGuard::new(driving("call-esc-2", "type"), &abort);
        drop(focus);
        assert!(esc_held(), "another op still drives");
        drop(typing);
        assert!(!esc_held(), "the ops ended: the bar lingers, Esc goes where it is pressed");
        esc_stops(false);
        let guard = DriveGuard::new(driving("call-esc-3", "click"), &abort);
        assert!(!esc_held(), "no bar (or automation's screen): Stop alone stops");
        drop(guard);
    }

    #[test]
    fn pointing_moves_the_pointer_and_counts_clicks() {
        let _alone = alone();
        let abort = AbortSignal::default();
        let guard = DriveGuard::new(driving("call-point-1", "click"), &abort);
        let pointer = || active().into_iter().find(|driving| driving.item_id == "call-point-1").and_then(|d| d.pointer);
        assert_eq!(pointer(), None);
        guard.point((40, 50), false);
        assert_eq!(pointer(), Some(Pointer { at: (40, 50), clicks: 0 }));
        guard.point((40, 50), true);
        guard.point((41, 52), true);
        assert_eq!(pointer(), Some(Pointer { at: (41, 52), clicks: 2 }));
    }

    #[test]
    fn heads_ups_wait_for_their_answer_and_go_without_a_host() {
        let _alone = alone();
        let abort = AbortSignal::default();
        set_host(false);
        assert_eq!(heads_up(request("call-hu-0"), &abort), Ok(()), "no IDE: no heads-up");
        assert!(heads_ups().is_empty());

        set_host(true);
        let answer_first = |given: Answer| {
            std::thread::spawn(move || {
                let id = loop {
                    if let Some(waiting) = heads_ups().first() {
                        break waiting.id;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                answer(id, given);
            })
        };
        let user = answer_first(Answer::Start);
        assert_eq!(heads_up(request("call-hu-1"), &abort), Ok(()));
        user.join().unwrap();
        let user = answer_first(Answer::NotNow);
        assert_eq!(heads_up(request("call-hu-2"), &abort), Err(NOT_NOW.to_owned()));
        user.join().unwrap();
        assert!(heads_ups().is_empty(), "answered ones are gone");

        // Stop fails the ones waiting.
        let stopper = std::thread::spawn(|| {
            while heads_ups().is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            stop();
        });
        assert_eq!(heads_up(request("call-hu-3"), &abort), Err(STOPPED.to_owned()));
        stopper.join().unwrap();

        // A cancelled turn stops waiting, and its heads-up goes.
        let cancelled = AbortSignal::default();
        let canceller = {
            let cancelled = cancelled.clone();
            std::thread::spawn(move || {
                while heads_ups().is_empty() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                cancelled.abort();
            })
        };
        assert_eq!(heads_up(request("call-hu-4"), &cancelled), Err(ABORTED.to_owned()));
        canceller.join().unwrap();
        assert!(heads_ups().is_empty());
        set_host(false);
    }
}
