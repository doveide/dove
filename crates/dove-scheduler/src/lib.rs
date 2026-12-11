//! UI-agnostic async execution and deterministic virtual-clock testing.
//!
//! # Architectural rule
//!
//! `dove-scheduler` depends only on `smol` and `std` — never on `gpui`,
//! `gpui-kit`, `gpui-base`, or `gpui-component`. Domain crates schedule
//! background work, debounced timers, and UI wakeups through [`Scheduler`],
//! allowing production code to run on [`AppScheduler`] and unit tests to run
//! on [`TestScheduler`] with a deterministic virtual clock and seeded task
//! ordering (zero wall-clock sleeps, zero flaky timer races).

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// Safety limit on task polls in a single [`TestScheduler::run_until_parked`]
/// call so an accidentally self-waking infinite loop fails fast instead of
/// hanging tests.
const MAX_POLLS_PER_RUN: usize = 100_000;

/// Pluggable callback used by domain code to nudge whichever UI event loop
/// hosts dove (GPUI today, a custom renderer later).
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Boxed future type used by [`Scheduler`] for object-safe dispatch.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Handle to a spawned task on either [`AppScheduler`] or [`TestScheduler`].
pub struct Task<T> {
    inner: TaskInner<T>,
}

enum TaskInner<T> {
    Smol(Option<smol::Task<T>>),
    Virtual(VirtualTaskHandle<T>),
}

impl<T> Task<T> {
    /// Let the task continue running even after this handle is dropped.
    pub fn detach(mut self) {
        match &mut self.inner {
            TaskInner::Smol(task) => {
                if let Some(t) = task.take() {
                    t.detach();
                }
            }
            TaskInner::Virtual(handle) => {
                handle.detached = true;
                if let Some(inner) = handle.inner.take() {
                    inner.detach();
                }
            }
        }
    }
}

impl<T> Future for Task<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `Task<T>` does not contain any self-referential fields;
        // `smol::Task<T>` is `Unpin` and `VirtualTaskHandle<T>` only stores
        // heap-allocated `Arc`/`Box` handles.
        let this = unsafe { self.get_unchecked_mut() };
        match &mut this.inner {
            TaskInner::Smol(task) => {
                let t = task.as_mut().expect("polled detached task");
                Pin::new(t).poll(cx)
            }
            TaskInner::Virtual(handle) => {
                let mut slot = handle.slot.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(val) = slot.result.take() {
                    Poll::Ready(val)
                } else {
                    slot.join_waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if let TaskInner::Virtual(handle) = &mut self.inner
            && !handle.detached
        {
            handle.slot.lock().unwrap_or_else(|e| e.into_inner()).cancelled = true;
            // Drop any wrapped inner task (cancels `smol::Task` on AppScheduler
            // or drops the `TestTaskEntry` on TestScheduler).
            drop(handle.inner.take());
            if let Some(entry) = handle.entry.take() {
                entry.cancelled.store(true, Ordering::SeqCst);
                // Drop the suspended future immediately (outside the mutex) so
                // any armed `VirtualTimer` or held resources are released now.
                let dropped = entry.future.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(dropped);
            }
        }
    }
}

/// A future that resolves after a requested [`Duration`] on a [`Scheduler`].
pub struct Timer {
    inner: TimerInner,
}

enum TimerInner {
    Smol(smol::Timer),
    Virtual(VirtualTimer),
}

impl Future for Timer {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.inner {
            TimerInner::Smol(timer) => Pin::new(timer).poll(cx).map(|_| ()),
            TimerInner::Virtual(timer) => Pin::new(timer).poll(cx),
        }
    }
}

/// UI-agnostic scheduler abstraction for background tasks, timers, and UI wakeups.
pub trait Scheduler: Send + Sync {
    /// Monotonic time elapsed since this scheduler started.
    fn now(&self) -> Duration;

    /// Spawn a background future that drives itself to completion.
    fn spawn_boxed(&self, future: BoxFuture<()>) -> Task<()>;

    /// Create a timer that resolves after `duration`.
    fn timer(&self, duration: Duration) -> Timer;

    /// Notify the host UI loop that domain state changed.
    fn wake_ui(&self);
}

/// Extension methods providing typed `spawn<T>` over [`Scheduler`] implementations.
pub trait SchedulerExt: Scheduler {
    /// Spawn a typed future and return a [`Task<T>`] handle.
    fn spawn<T, F>(&self, future: F) -> Task<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let slot = Arc::new(Mutex::new(VirtualSlot::<T>::default()));
        let slot_bg = Arc::clone(&slot);
        let inner = self.spawn_boxed(Box::pin(async move {
            let output = future.await;
            let waker = {
                let mut guard = slot_bg.lock().unwrap_or_else(|e| e.into_inner());
                if guard.cancelled {
                    return;
                }
                guard.result = Some(output);
                guard.join_waker.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        }));
        Task { inner: TaskInner::Virtual(VirtualTaskHandle { slot, detached: false, inner: Some(Box::new(inner)), entry: None }) }
    }
}

impl<S: Scheduler + ?Sized> SchedulerExt for S {}

/// Production scheduler backed by `smol`'s multi-threaded work-stealing executor.
pub struct AppScheduler {
    epoch: Instant,
    wake: Option<WakeCallback>,
}

impl Default for AppScheduler {
    fn default() -> Self {
        Self::new(None)
    }
}

impl AppScheduler {
    /// Construct an [`AppScheduler`] with an optional UI wake callback.
    pub fn new(wake: Option<WakeCallback>) -> Self {
        Self { epoch: Instant::now(), wake }
    }

    /// Spawn a typed future directly onto `smol` without extra wrapping.
    pub fn spawn_typed<T, F>(&self, future: F) -> Task<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        Task { inner: TaskInner::Smol(Some(smol::spawn(future))) }
    }
}

impl Scheduler for AppScheduler {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    fn spawn_boxed(&self, future: BoxFuture<()>) -> Task<()> {
        Task { inner: TaskInner::Smol(Some(smol::spawn(future))) }
    }

    fn timer(&self, duration: Duration) -> Timer {
        Timer { inner: TimerInner::Smol(smol::Timer::after(duration)) }
    }

    fn wake_ui(&self) {
        if let Some(cb) = &self.wake {
            cb();
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic virtual-clock TestScheduler
// ---------------------------------------------------------------------------

struct VirtualSlot<T> {
    result: Option<T>,
    join_waker: Option<Waker>,
    cancelled: bool,
}

impl<T> Default for VirtualSlot<T> {
    fn default() -> Self {
        Self { result: None, join_waker: None, cancelled: false }
    }
}

struct VirtualTaskHandle<T> {
    slot: Arc<Mutex<VirtualSlot<T>>>,
    detached: bool,
    inner: Option<Box<Task<()>>>,
    entry: Option<Arc<TestTaskEntry>>,
}

struct TestTaskEntry {
    future: Mutex<Option<BoxFuture<()>>>,
    queued: AtomicBool,
    cancelled: AtomicBool,
}

struct TimerEntry {
    id: u64,
    waker: Option<Waker>,
}

struct TestState {
    now: Duration,
    rng: u64,
    next_timer_id: u64,
    runnable: VecDeque<Arc<TestTaskEntry>>,
    timers: BTreeMap<Duration, Vec<TimerEntry>>,
}

impl TestState {
    fn next_rand(&mut self) -> u64 {
        // xorshift64* — deterministic, zero external dependencies.
        let mut x = self.rng;
        if x == 0 {
            x = 0x9e37_79b9_7f4a_7c15;
        }
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn pop_seeded(&mut self) -> Option<Arc<TestTaskEntry>> {
        let len = self.runnable.len();
        if len == 0 {
            return None;
        }
        if len == 1 {
            return self.runnable.pop_front();
        }
        let idx = (self.next_rand() as usize) % len;
        self.runnable.remove(idx)
    }
}

struct TestTaskWaker {
    state: Arc<Mutex<TestState>>,
    entry: Arc<TestTaskEntry>,
}

impl Wake for TestTaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if self.entry.cancelled.load(Ordering::SeqCst) {
            return;
        }
        if !self.entry.queued.swap(true, Ordering::SeqCst) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).runnable.push_back(Arc::clone(&self.entry));
        }
    }
}

struct VirtualTimer {
    state: Arc<Mutex<TestState>>,
    deadline: Duration,
    id: u64,
    registered: bool,
}

impl Future for VirtualTimer {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = this.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.now >= this.deadline {
            return Poll::Ready(());
        }
        let entries = state.timers.entry(this.deadline).or_default();
        if this.registered {
            if let Some(entry) = entries.iter_mut().find(|e| e.id == this.id) {
                entry.waker = Some(cx.waker().clone());
            } else {
                entries.push(TimerEntry { id: this.id, waker: Some(cx.waker().clone()) });
            }
        } else {
            this.registered = true;
            entries.push(TimerEntry { id: this.id, waker: Some(cx.waker().clone()) });
        }
        Poll::Pending
    }
}

impl Drop for VirtualTimer {
    fn drop(&mut self) {
        if self.registered {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entries) = state.timers.get_mut(&self.deadline) {
                entries.retain(|e| e.id != self.id);
                if entries.is_empty() {
                    state.timers.remove(&self.deadline);
                }
            }
        }
    }
}

/// Deterministic virtual-clock scheduler for fast, flake-free async tests.
///
/// Tasks spawned onto a `TestScheduler` are polled in a reproducible order
/// controlled by `seed`, and timers advance strictly via [`Self::advance_clock`]
/// rather than wall-clock sleeps.
#[derive(Clone)]
pub struct TestScheduler {
    state: Arc<Mutex<TestState>>,
    run_lock: Arc<Mutex<()>>,
    wake_count: Arc<AtomicUsize>,
    wake_cb: Option<WakeCallback>,
    seed: u64,
    polls: Arc<AtomicU64>,
}

impl TestScheduler {
    /// Create a deterministic test scheduler with the given PRNG seed.
    pub fn new(seed: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(TestState {
                now: Duration::ZERO,
                rng: if seed == 0 { 0xd1b5_4a32_d192_ed03 } else { seed },
                next_timer_id: 1,
                runnable: VecDeque::new(),
                timers: BTreeMap::new(),
            })),
            run_lock: Arc::new(Mutex::new(())),
            wake_count: Arc::new(AtomicUsize::new(0)),
            wake_cb: None,
            seed,
            polls: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Attach a custom UI wake callback in addition to counting wakeups.
    pub fn with_wake_callback(mut self, cb: WakeCallback) -> Self {
        self.wake_cb = Some(cb);
        self
    }

    /// Return the seed used to initialize this scheduler.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Number of times [`Scheduler::wake_ui`] has been invoked.
    pub fn wake_count(&self) -> usize {
        self.wake_count.load(Ordering::SeqCst)
    }

    /// Total number of task polls executed so far.
    pub fn total_polls(&self) -> u64 {
        self.polls.load(Ordering::SeqCst)
    }

    /// Number of currently armed timers waiting on virtual time.
    pub fn pending_timers(&self) -> usize {
        self.state.lock().unwrap().timers.values().map(Vec::len).sum()
    }

    /// Poll all currently runnable tasks in seeded order until none remain ready.
    ///
    /// Returns the number of task polls executed in this call.
    pub fn run_until_parked(&self) -> usize {
        // Serialize concurrent callers so a task's future is never observed as
        // `None` by a second runner while in-flight, preventing lost wakeups.
        let _run_guard = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut local_polls = 0;
        loop {
            let next = self.state.lock().unwrap().pop_seeded();
            let Some(entry) = next else {
                break;
            };
            entry.queued.store(false, Ordering::SeqCst);
            let mut fut_slot = entry.future.lock().unwrap_or_else(|e| e.into_inner());
            let Some(mut fut) = fut_slot.take() else {
                continue;
            };
            // Drop lock before polling or dropping so the task can spawn/register timers.
            drop(fut_slot);

            if entry.cancelled.load(Ordering::SeqCst) {
                drop(fut);
                continue;
            }

            assert!(
                local_polls < MAX_POLLS_PER_RUN,
                "TestScheduler::run_until_parked exceeded {MAX_POLLS_PER_RUN} polls (likely a self-waking loop)"
            );
            let waker = Waker::from(Arc::new(TestTaskWaker { state: Arc::clone(&self.state), entry: Arc::clone(&entry) }));
            let mut cx = Context::from_waker(&waker);
            local_polls += 1;
            self.polls.fetch_add(1, Ordering::Relaxed);
            if fut.as_mut().poll(&mut cx).is_pending() {
                if entry.cancelled.load(Ordering::SeqCst) {
                    drop(fut);
                } else {
                    *entry.future.lock().unwrap_or_else(|e| e.into_inner()) = Some(fut);
                }
            }
        }
        local_polls
    }

    /// Advance the virtual clock by `delta`, firing intermediate timers in
    /// chronological order and running all newly woken tasks to quiescence.
    pub fn advance_clock(&self, delta: Duration) {
        self.run_until_parked();
        let target = self.state.lock().unwrap().now.saturating_add(delta);
        loop {
            let next_deadline = {
                let state = self.state.lock().unwrap();
                state.timers.keys().next().copied().filter(|&d| d <= target)
            };
            let Some(deadline) = next_deadline else {
                break;
            };
            let wakers: Vec<Waker> = {
                let mut state = self.state.lock().unwrap();
                state.now = deadline;
                let entries = state.timers.remove(&deadline).unwrap_or_default();
                let mut out = Vec::with_capacity(entries.len());
                for entry in entries {
                    if let Some(w) = entry.waker {
                        out.push(w);
                    }
                }
                out
            };
            for w in wakers {
                w.wake();
            }
            self.run_until_parked();
        }
        self.state.lock().unwrap().now = target;
        self.run_until_parked();
    }
}

impl Scheduler for TestScheduler {
    fn now(&self) -> Duration {
        self.state.lock().unwrap().now
    }

    fn spawn_boxed(&self, future: BoxFuture<()>) -> Task<()> {
        let slot = Arc::new(Mutex::new(VirtualSlot::<()>::default()));
        let slot_bg = Arc::clone(&slot);
        let wrapped: BoxFuture<()> = Box::pin(async move {
            future.await;
            let waker = {
                let mut guard = slot_bg.lock().unwrap_or_else(|e| e.into_inner());
                if guard.cancelled {
                    return;
                }
                guard.result = Some(());
                guard.join_waker.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        });
        let entry =
            Arc::new(TestTaskEntry { future: Mutex::new(Some(wrapped)), queued: AtomicBool::new(true), cancelled: AtomicBool::new(false) });
        self.state.lock().unwrap().runnable.push_back(Arc::clone(&entry));
        Task { inner: TaskInner::Virtual(VirtualTaskHandle { slot, detached: false, inner: None, entry: Some(entry) }) }
    }

    fn timer(&self, duration: Duration) -> Timer {
        let mut state = self.state.lock().unwrap();
        let deadline = state.now.saturating_add(duration);
        let id = state.next_timer_id;
        state.next_timer_id += 1;
        drop(state);
        Timer { inner: TimerInner::Virtual(VirtualTimer { state: Arc::clone(&self.state), deadline, id, registered: false }) }
    }

    fn wake_ui(&self) {
        self.wake_count.fetch_add(1, Ordering::SeqCst);
        if let Some(cb) = &self.wake_cb {
            cb();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_clock_fires_timers_in_order_without_sleeping() {
        let wall_start = Instant::now();
        let sched = TestScheduler::new(42);
        let log = Arc::new(Mutex::new(Vec::<(&'static str, Duration)>::new()));

        let s1 = sched.clone();
        let l1 = Arc::clone(&log);
        sched
            .spawn(async move {
                s1.timer(Duration::from_secs(3600)).await;
                l1.lock().unwrap().push(("one_hour", s1.now()));
                s1.wake_ui();
            })
            .detach();

        let s2 = sched.clone();
        let l2 = Arc::clone(&log);
        sched
            .spawn(async move {
                s2.timer(Duration::from_secs(60)).await;
                l2.lock().unwrap().push(("one_minute", s2.now()));
                s2.wake_ui();
            })
            .detach();

        sched.run_until_parked();
        assert_eq!(sched.pending_timers(), 2);
        assert!(log.lock().unwrap().is_empty());

        sched.advance_clock(Duration::from_secs(30));
        assert!(log.lock().unwrap().is_empty());

        sched.advance_clock(Duration::from_secs(30));
        assert_eq!(*log.lock().unwrap(), vec![("one_minute", Duration::from_secs(60))]);
        assert_eq!(sched.wake_count(), 1);

        sched.advance_clock(Duration::from_secs(4000));
        assert_eq!(*log.lock().unwrap(), vec![("one_minute", Duration::from_secs(60)), ("one_hour", Duration::from_secs(3600)),]);
        assert_eq!(sched.wake_count(), 2);
        // Advancing > 1 hour of virtual time finishes in sub-millisecond wall time.
        assert!(wall_start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn seeded_interleaving_is_reproducible_and_varies_across_seeds() {
        fn run_with_seed(seed: u64) -> Vec<usize> {
            let sched = TestScheduler::new(seed);
            let order = Arc::new(Mutex::new(Vec::new()));
            for id in 0..12 {
                let o = Arc::clone(&order);
                sched
                    .spawn(async move {
                        o.lock().unwrap().push(id);
                    })
                    .detach();
            }
            sched.run_until_parked();
            let guard = order.lock().unwrap();
            guard.clone()
        }

        let a1 = run_with_seed(1337);
        let a2 = run_with_seed(1337);
        let b1 = run_with_seed(9001);
        assert_eq!(a1, a2, "same seed must replay identical task order");
        assert_ne!(a1, b1, "different seeds should explore distinct schedules");
    }

    #[test]
    fn app_scheduler_runs_background_task_and_wakes_ui() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let sched = AppScheduler::new(Some(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        })));

        let value = smol::block_on(async {
            let task = sched.spawn_typed(async { 21 * 2 });
            sched.timer(Duration::from_millis(1)).await;
            sched.wake_ui();
            task.await
        });

        assert_eq!(value, 42);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_task_cancels_suspended_future_and_disarms_timer() {
        let sched = TestScheduler::new(7);
        let ran_after_timer = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_after_timer);
        let s = sched.clone();
        let task = sched.spawn(async move {
            s.timer(Duration::from_secs(10)).await;
            flag.store(true, Ordering::SeqCst);
        });

        sched.run_until_parked();
        assert_eq!(sched.pending_timers(), 1);

        // Dropping the task without detaching drops its future immediately and disarms its timer.
        drop(task);
        assert_eq!(sched.pending_timers(), 0);

        sched.advance_clock(Duration::from_secs(60));
        assert!(!ran_after_timer.load(Ordering::SeqCst));
    }

    #[test]
    fn dropping_virtual_timer_removes_it_from_pending_timers() {
        let sched = TestScheduler::new(11);
        let timer = sched.timer(Duration::from_secs(5));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut pinned = Box::pin(timer);
        assert!(pinned.as_mut().poll(&mut cx).is_pending());
        assert_eq!(sched.pending_timers(), 1);
        drop(pinned);
        assert_eq!(sched.pending_timers(), 0);
    }

    #[test]
    fn task_future_supports_non_unpin_outputs() {
        struct NonUnpin(#[allow(dead_code)] std::marker::PhantomPinned, usize);
        let sched = TestScheduler::new(3);
        let task = sched.spawn(async { NonUnpin(std::marker::PhantomPinned, 99) });
        sched.run_until_parked();
        let out = smol::block_on(task);
        assert_eq!(out.1, 99);
    }
}
