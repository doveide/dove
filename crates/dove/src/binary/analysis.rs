//! Whole-file analysis: each open binary's sweep, which decompiles every
//! function on the engine's sweep workers in the background. One
//! [`Analysis`] per [`BinarySession`] ([`Analysis::of`]) starts a binary's
//! sweep when it becomes ready (when "Analyze the whole file when it
//! opens" is on), resumes the sweep the store already holds, follows it
//! until it ends and reads each function's result. Views observe it: the
//! sidebar's status line and its reading progress (state 2), the function
//! list's partial marks, the Overview and the Output pane.
//!
//! At most [`MAX_RUNNING`] sweeps run at once per project; more wait their
//! turn in the order they were asked for.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use dove_binary::{
    CallError, Client,
    wire::sweep::{self, JobReply, JobReport, JobState, ResultPage},
};
use gpui_kit::*;

use super::session::{BinaryKey, BinarySession, NoteLevel, SessionEvent};

pub use dove_binary::wire::sweep::{Counts, FunctionResult};

/// Why a file that isn't a program has no analysis.
pub const UNREADABLE: &str = "This file holds no code Dove can read.";
/// Java and WebAssembly have no native code to sweep.
pub const MANAGED: &str = "Its code is read one method at a time: open one from its methods list.";

/// Sweeps that run at once in one project; each holds engine workers.
pub const MAX_RUNNING: usize = 2;

/// How often a running sweep's function results are read again.
const RESULTS_EVERY: Duration = Duration::from_millis(1500);
/// Result pages read on each of those refreshes; the rest are read when
/// the sweep ends.
const RESULT_PAGES_WHILE_RUNNING: usize = 4;
/// Result pages read at most for one binary (the function list's own cap).
const MAX_RESULT_PAGES: usize = 8192;

/// Where a binary's analysis stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Asked for; another binary's sweep runs first.
    Waiting,
    /// Looking for a saved sweep or starting one.
    Starting,
    Running,
    /// Every function has a result.
    Finished,
    /// The sweep ended with functions left: why, in the user's words.
    Stopped(String),
    /// The engine failed the sweep: its message. Results so far are kept.
    Failed(String),
    /// The file has no native code to sweep (a container, managed code):
    /// the engine's message.
    Unsupported(String),
}

impl Phase {
    /// The sweep is waiting, starting or running.
    pub fn is_active(&self) -> bool {
        matches!(self, Phase::Waiting | Phase::Starting | Phase::Running)
    }
}

/// One binary's analysis.
pub struct Run {
    pub phase: Phase,
    pub sweep_id: Option<String>,
    /// The engine's counts, once the sweep reported them.
    pub counts: Option<Counts>,
    /// Workers the sweep runs on ("Decompiling, 4 at a time").
    pub workers: Option<usize>,
    /// How long the sweep ran (its own time once it ended); `None` for a
    /// sweep finished before this session.
    pub elapsed: Option<Duration>,
    /// When the sweep should end at its current pace.
    pub eta: Option<Duration>,
    /// When this session asked for it.
    pub asked: Instant,
    pace: Pace,
    results: HashMap<u64, FunctionResult>,
    /// The first result page that still had a pending row.
    scan_from: usize,
    stop_asked: bool,
    client: Option<Client>,
    binary_id: Option<String>,
    task: Option<Task<()>>,
}

impl Run {
    fn new() -> Run {
        Run {
            phase: Phase::Waiting,
            sweep_id: None,
            counts: None,
            workers: None,
            elapsed: None,
            eta: None,
            asked: Instant::now(),
            pace: Pace::default(),
            results: HashMap::new(),
            scan_from: 0,
            stop_asked: false,
            client: None,
            binary_id: None,
            task: None,
        }
    }

    /// Quarters of the functions done (0 to 4), once counted.
    fn quarter(&self) -> Option<usize> {
        self.counts.filter(|counts| counts.candidates > 0).map(|counts| counts.done() * 4 / counts.candidates)
    }

    /// The result of the function that starts at `address`, once read.
    pub fn result(&self, address: u64) -> Option<FunctionResult> {
        self.results.get(&address).copied()
    }

    /// Functions whose result is partial.
    pub fn partial(&self) -> impl Iterator<Item = u64> + '_ {
        self.results.iter().filter(|(_, result)| **result == FunctionResult::Partial).map(|(address, _)| *address)
    }

    fn apply(&mut self, report: &JobReport, now: Instant) {
        self.sweep_id = Some(report.sweep_id.clone());
        if report.counts.is_some() {
            self.counts = report.counts;
        }
        self.workers = report.workers.or(self.workers);
        if let Some(elapsed) = report.elapsed_ms {
            self.elapsed = Some(Duration::from_millis(elapsed));
        }
        self.phase = phase_of(&report.state, self.counts.as_ref());
        self.eta = match (&self.phase, self.counts) {
            (Phase::Running, Some(counts)) => self.pace.observe(counts.done(), now).and_then(|rate| eta(counts.pending, rate)),
            _ => None,
        };
    }
}

/// The Output pane's line for `run` after it was in `phase` with `quarter`
/// of its functions done: a new phase, or another quarter done.
fn log_line(run: &Run, phase: &Phase, quarter: Option<usize>) -> Option<(NoteLevel, String)> {
    let counts = run.counts;
    let of = |counts: Counts| format!("{} of {}", counts.done(), counts.candidates);
    if run.phase == *phase {
        let now = run.quarter()?;
        return (run.phase == Phase::Running && quarter.is_some_and(|quarter| now > quarter))
            .then(|| (NoteLevel::Info, format!("Decompiled {}", counts.map(of).unwrap_or_default())));
    }
    Some(match &run.phase {
        Phase::Waiting => (NoteLevel::Info, "Whole-file analysis waits for another file to finish".to_owned()),
        Phase::Starting => return None,
        Phase::Running => match counts {
            Some(counts) => (NoteLevel::Info, format!("Analyzing the whole file: {} functions", counts.candidates)),
            None => (NoteLevel::Info, "Analyzing the whole file".to_owned()),
        },
        Phase::Finished => match (counts, run.elapsed) {
            (Some(counts), Some(elapsed)) => {
                (NoteLevel::Info, format!("Decompiled all {} functions in {}", counts.candidates, duration_text(elapsed)))
            }
            (Some(counts), None) => (NoteLevel::Info, format!("All {} functions were decompiled before", counts.candidates)),
            (None, _) => (NoteLevel::Info, "Whole-file analysis finished".to_owned()),
        },
        Phase::Stopped(reason) => {
            (NoteLevel::Warning, format!("Analysis stopped at {}: {reason}", counts.map(of).unwrap_or_else(|| "the start".to_owned())))
        }
        Phase::Failed(message) => (NoteLevel::Error, format!("Analysis failed: {message}")),
        Phase::Unsupported(message) => (NoteLevel::Info, format!("No whole-file analysis for this file: {message}")),
    })
}

/// A duration as the sidebar and the Output pane say it: "0.6 s", "12 s",
/// "3 min".
pub fn duration_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds < 10. {
        format!("{seconds:.1} s")
    } else if seconds < 120. {
        format!("{} s", seconds.round() as u64)
    } else {
        format!("{} min", (seconds / 60.).round() as u64)
    }
}

/// The phase a job's state means.
fn phase_of(state: &JobState, counts: Option<&Counts>) -> Phase {
    match state {
        JobState::Running => Phase::Running,
        JobState::Finished(_) if counts.is_some_and(|counts| counts.pending == 0) => Phase::Finished,
        JobState::Finished(reason) => Phase::Stopped(sweep::stop_reason_text(reason)),
        JobState::Failed(message) => Phase::Failed(message.clone()),
    }
}

/// The sweep's pace over this session: results per second since the first
/// report with counts.
#[derive(Default)]
struct Pace {
    first: Option<(usize, Instant)>,
}

impl Pace {
    fn observe(&mut self, done: usize, now: Instant) -> Option<f64> {
        let (first_done, since) = *self.first.get_or_insert((done, now));
        let seconds = now.saturating_duration_since(since).as_secs_f64();
        (seconds >= 0.5 && done > first_done).then(|| (done - first_done) as f64 / seconds)
    }
}

/// How long `pending` results take at `rate` a second, whole seconds.
fn eta(pending: usize, rate: f64) -> Option<Duration> {
    (rate > 0.).then(|| Duration::from_secs((pending as f64 / rate).ceil() as u64))
}

/// The analyses of one project's binaries.
pub struct Analysis {
    session: WeakEntity<BinarySession>,
    runs: HashMap<BinaryKey, Run>,
    _subscription: Subscription,
}

#[derive(Default)]
struct Registry(HashMap<EntityId, Entity<Analysis>>);

impl Global for Registry {}

impl Analysis {
    /// The analysis of `session`'s binaries, made with it the first time.
    pub fn of(session: &Entity<BinarySession>, cx: &mut App) -> Entity<Analysis> {
        let id = session.entity_id();
        if let Some(analysis) = cx.try_global::<Registry>().and_then(|registry| registry.0.get(&id)) {
            return analysis.clone();
        }
        let analysis = cx.new(|cx| Analysis::new(session, cx));
        cx.default_global::<Registry>().0.insert(id, analysis.clone());
        cx.observe_release(session, move |_, cx| {
            cx.default_global::<Registry>().0.remove(&id);
        })
        .detach();
        analysis
    }

    fn new(session: &Entity<BinarySession>, cx: &mut Context<Self>) -> Analysis {
        let subscription = cx.subscribe(session, |this, session, event: &SessionEvent, cx| match *event {
            SessionEvent::Ready(key) => this.opened(&session, key, cx),
            SessionEvent::Closed(key) => this.closed(key, cx),
            _ => {}
        });
        let mut this = Analysis { session: session.downgrade(), runs: HashMap::new(), _subscription: subscription };
        let ready: Vec<BinaryKey> =
            session.read(cx).binaries().iter().filter(|binary| binary.is_ready()).map(|binary| binary.key).collect();
        for key in ready {
            this.opened(session, key, cx);
        }
        this
    }

    /// `key`'s analysis, once asked for.
    pub fn run(&self, key: BinaryKey) -> Option<&Run> {
        self.runs.get(&key)
    }

    /// Analyse `key` (again): resumes its sweep, keeping the results so far.
    pub fn start(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if self.runs.get(&key).is_some_and(|run| run.phase.is_active()) {
            return;
        }
        let mut run = Run::new();
        if let Some(old) = self.runs.remove(&key) {
            run.results = old.results;
            run.sweep_id = old.sweep_id;
            run.counts = old.counts;
        }
        self.runs.insert(key, run);
        self.admit(cx);
        cx.notify();
    }

    /// Stop `key`'s sweep after its current functions; what it read stays.
    pub fn stop(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get_mut(&key) else {
            return;
        };
        match run.phase {
            Phase::Waiting => {
                run.phase = Phase::Stopped(sweep::stop_reason_text("cancelled"));
                self.admit(cx);
            }
            Phase::Starting | Phase::Running => run.stop_asked = true,
            _ => {}
        }
        cx.notify();
    }

    fn opened(&mut self, session: &Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) {
        let session = session.read(cx);
        let Some(binary) = session.get(key).filter(|binary| binary.is_ready()) else {
            return;
        };
        if self.runs.contains_key(&key) {
            return;
        }
        // A file the engine can't place (a PDF, a picture) has no code to
        // sweep.
        let format = binary.facts.as_ref().map(|facts| facts.format.to_lowercase()).unwrap_or_default();
        let plain = if matches!(format.as_str(), "unknown" | "unknown format" | "not a program") {
            Some(UNREADABLE)
        } else if crate::pages::binary::package::managed_only(binary) {
            Some(MANAGED)
        } else {
            None
        };
        if let Some(why) = plain {
            let mut run = Run::new();
            run.phase = Phase::Unsupported(why.to_owned());
            self.runs.insert(key, run);
            cx.notify();
            return;
        }
        if crate::ai::binary::analyze_on_open(&session.root(cx)) {
            self.start(key, cx);
        }
    }

    fn closed(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(run) = self.runs.remove(&key) else {
            return;
        };
        // The engine's job would keep its workers busy for a file no one
        // reads any more.
        if run.phase == Phase::Running
            && let Some(sweep_id) = run.sweep_id
            && let Some(client) = run.client
            && let Some(binary_id) = run.binary_id
        {
            cx.background_spawn(async move {
                let _ = client.call("cancel_sweep", sweep::cancel_arguments(&binary_id, &sweep_id)).await;
            })
            .detach();
        }
        self.admit(cx);
        cx.notify();
    }

    /// Start the waiting runs while fewer than [`MAX_RUNNING`] are active,
    /// longest waiting first.
    fn admit(&mut self, cx: &mut Context<Self>) {
        let running = self.runs.values().filter(|run| run.task.is_some()).count();
        let mut waiting: Vec<(Instant, BinaryKey)> = self
            .runs
            .iter()
            .filter(|(_, run)| run.phase == Phase::Waiting && run.task.is_none())
            .map(|(key, run)| (run.asked, *key))
            .collect();
        waiting.sort();
        for (_, key) in waiting.into_iter().take(MAX_RUNNING.saturating_sub(running)) {
            let Some(session) = self.session.upgrade() else {
                return;
            };
            let Some((client, binary_id)) = engine(&session, key, cx) else {
                continue;
            };
            let resume = self.runs.get(&key).and_then(|run| run.sweep_id.clone());
            let run_client = client.clone();
            let run_binary_id = binary_id.clone();
            let task = cx.spawn(async move |this, cx| {
                let outcome = follow(&this, key, &client, &binary_id, resume, cx).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(run) = this.runs.get_mut(&key) {
                        let before = (run.phase.clone(), run.quarter());
                        run.task = None;
                        run.client = None;
                        run.eta = None;
                        if let Err(message) = outcome {
                            run.phase = Phase::Failed(message);
                        }
                        this.log(key, before, cx);
                    }
                    this.admit(cx);
                    cx.notify();
                });
            });
            if let Some(run) = self.runs.get_mut(&key) {
                run.phase = Phase::Starting;
                run.client = Some(run_client);
                run.binary_id = Some(run_binary_id);
                run.task = Some(task);
            }
        }
    }

    /// Tell the Output pane what changed in `key`'s run since `before` (its
    /// phase and the quarter of functions done).
    fn log(&self, key: BinaryKey, (phase, quarter): (Phase, Option<usize>), cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(&key) else {
            return;
        };
        let Some((level, text)) = log_line(run, &phase, quarter) else {
            return;
        };
        if let Some(session) = self.session.upgrade() {
            session.update(cx, |session, cx| session.note(Some(key), level, text, cx));
        }
    }
}

/// The client and engine ID of `key`, once it is ready.
fn engine(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> Option<(Client, String)> {
    let binary = session.read(cx).get(key)?;
    Some((binary.client.clone()?, binary.binary_id.clone()?))
}

fn message(error: CallError) -> String {
    dove_binary::wire::text::document(&error.message())
}

/// Find or start `key`'s sweep and follow it to its end.
async fn follow(
    this: &WeakEntity<Analysis>,
    key: BinaryKey,
    client: &Client,
    binary_id: &str,
    resume: Option<String>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let executor = cx.background_executor().clone();
    let resume = match resume {
        Some(id) => Some(id),
        None => {
            let store = client.call("list_store", sweep::store_arguments(binary_id)).await.map_err(message)?;
            match sweep::stored_sweep(&store, binary_id) {
                // Analysed in an earlier session: nothing to run.
                Some((id, counts)) if counts.pending == 0 => {
                    let report = JobReport {
                        sweep_id: id.clone(),
                        state: JobState::Finished("finished".to_owned()),
                        counts: Some(counts),
                        elapsed_ms: None,
                        workers: None,
                    };
                    update(this, key, cx, |run| run.apply(&report, Instant::now()))?;
                    read_results(this, key, client, binary_id, &id, None, cx).await?;
                    return Ok(());
                }
                stored => stored.map(|(id, _)| id),
            }
        }
    };
    let mut reply = loop {
        let reply = client.call("start_sweep", sweep::start_arguments(binary_id, resume.as_deref())).await.map_err(message)?;
        match JobReply::parse(&reply, binary_id, resume.as_deref())? {
            JobReply::Busy { after_ms } => executor.timer(Duration::from_millis(after_ms)).await,
            JobReply::Unsupported(why) => {
                update(this, key, cx, |run| run.phase = Phase::Unsupported(why))?;
                return Ok(());
            }
            JobReply::Report(report) => break report,
        }
    };
    let sweep_id = reply.sweep_id.clone();
    let mut read_at: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let stop = update(this, key, cx, |run| {
            run.apply(&reply, now);
            run.stop_asked
        })?;
        if reply.state != JobState::Running {
            read_results(this, key, client, binary_id, &sweep_id, None, cx).await?;
            return Ok(());
        }
        if read_at.is_none_or(|at| now.saturating_duration_since(at) >= RESULTS_EVERY) {
            read_at = Some(now);
            read_results(this, key, client, binary_id, &sweep_id, Some(RESULT_PAGES_WHILE_RUNNING), cx).await?;
        }
        let (tool, arguments) = if stop {
            ("cancel_sweep", sweep::cancel_arguments(binary_id, &sweep_id))
        } else {
            ("sweep_job_status", sweep::status_arguments(binary_id, &sweep_id))
        };
        let answer = client.call(tool, arguments).await.map_err(message)?;
        match JobReply::parse(&answer, binary_id, Some(&sweep_id))? {
            JobReply::Report(report) => reply = report,
            JobReply::Busy { after_ms } => executor.timer(Duration::from_millis(after_ms)).await,
            JobReply::Unsupported(why) => return Err(why),
        }
    }
}

/// Read `sweep_id`'s function results from the first page with a pending
/// row: `pages` of them while it runs, all when it has ended.
async fn read_results(
    this: &WeakEntity<Analysis>,
    key: BinaryKey,
    client: &Client,
    binary_id: &str,
    sweep_id: &str,
    pages: Option<usize>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let mut offset = update(this, key, cx, |run| run.scan_from)?;
    let mut first_pending: Option<usize> = None;
    for _ in 0..pages.unwrap_or(MAX_RESULT_PAGES) {
        let reply = client
            .call("read_sweep_page", sweep::page_arguments(binary_id, sweep_id, offset, sweep::RESULT_PAGE))
            .await
            .map_err(message)?;
        let page = ResultPage::parse(&reply, binary_id, sweep_id, offset)?;
        if first_pending.is_none() && page.rows.iter().any(|(_, result)| *result == FunctionResult::Pending) {
            first_pending = Some(offset);
        }
        let end = offset + page.rows.len();
        update(this, key, cx, |run| run.results.extend(page.rows))?;
        match page.next_offset {
            Some(next) => offset = next,
            None => {
                offset = end;
                break;
            }
        }
    }
    update(this, key, cx, |run| run.scan_from = first_pending.unwrap_or(offset))?;
    Ok(())
}

/// Change `key`'s run and tell the views (and the Output pane, when its
/// phase or quarter changed); an error when the binary closed (or the
/// analysis is gone), which ends its task.
fn update<R>(this: &WeakEntity<Analysis>, key: BinaryKey, cx: &mut AsyncApp, change: impl FnOnce(&mut Run) -> R) -> Result<R, String> {
    this.update(cx, |this, cx| {
        let run = this.runs.get_mut(&key)?;
        let before = (run.phase.clone(), run.quarter());
        let value = change(run);
        this.log(key, before, cx);
        cx.notify();
        Some(value)
    })
    .ok()
    .flatten()
    .ok_or_else(|| "The binary was closed.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn report(state: JobState, done: usize, of: usize, elapsed_ms: u64) -> JobReport {
        JobReport {
            sweep_id: "b".repeat(64),
            state,
            counts: Some(Counts { candidates: of, pending: of - done, complete: done, ..Counts::default() }),
            elapsed_ms: Some(elapsed_ms),
            workers: Some(4),
        }
    }

    #[test]
    fn a_run_goes_from_running_to_finished() {
        let start = Instant::now();
        let mut run = Run::new();
        run.apply(&report(JobState::Running, 100, 1000, 1000), start);
        assert_eq!(run.phase, Phase::Running);
        assert_eq!(run.eta, None, "no pace from one report");
        // 400 more in 2 s: 200 a second, 500 left take about 3 s.
        run.apply(&report(JobState::Running, 500, 1000, 3000), start + Duration::from_secs(2));
        assert_eq!(run.eta, Some(Duration::from_secs(3)));
        assert_eq!(run.workers, Some(4));
        run.apply(&report(JobState::Finished("finished".into()), 1000, 1000, 5600), start + Duration::from_secs(4));
        assert_eq!(run.phase, Phase::Finished);
        assert_eq!((run.eta, run.elapsed), (None, Some(Duration::from_millis(5600))));
        assert!(!run.phase.is_active());
    }

    #[test]
    fn a_sweep_that_ends_with_functions_left_stopped_and_says_why() {
        let mut run = Run::new();
        run.apply(&report(JobState::Finished("time_budget".into()), 10, 20, 50), Instant::now());
        assert_eq!(run.phase, Phase::Stopped("the time limit".into()));
        run.apply(&report(JobState::Finished("cancelled".into()), 10, 20, 50), Instant::now());
        assert_eq!(run.phase, Phase::Stopped("stopped".into()));
        run.apply(&report(JobState::Failed("worker crashed".into()), 10, 20, 50), Instant::now());
        assert_eq!(run.phase, Phase::Failed("worker crashed".into()));
    }

    #[test]
    fn the_output_pane_hears_each_phase_and_quarter() {
        let start = Instant::now();
        let mut run = Run::new();
        let line = |run: &Run, phase: &Phase, quarter| log_line(run, phase, quarter).map(|(_, text)| text);
        run.apply(&report(JobState::Running, 100, 1000, 1000), start);
        assert_eq!(line(&run, &Phase::Starting, None).as_deref(), Some("Analyzing the whole file: 1000 functions"));
        assert_eq!(line(&run, &Phase::Running, Some(0)), None, "the same quarter says nothing");
        let before = run.quarter();
        run.apply(&report(JobState::Running, 260, 1000, 2000), start);
        assert_eq!(line(&run, &Phase::Running, before).as_deref(), Some("Decompiled 260 of 1000"));
        run.apply(&report(JobState::Finished("finished".into()), 1000, 1000, 612), start);
        assert_eq!(line(&run, &Phase::Running, Some(1)).as_deref(), Some("Decompiled all 1000 functions in 0.6 s"));
        run.apply(&report(JobState::Finished("time_budget".into()), 10, 20, 50), start);
        assert_eq!(line(&run, &Phase::Running, Some(1)).as_deref(), Some("Analysis stopped at 10 of 20: the time limit"));
    }

    #[test]
    fn partial_results_are_counted() {
        let mut run = Run::new();
        run.results.extend([(0x10, FunctionResult::Partial), (0x20, FunctionResult::Complete), (0x30, FunctionResult::Partial)]);
        let mut partial: Vec<u64> = run.partial().collect();
        partial.sort();
        assert_eq!(partial, [0x10, 0x30]);
        assert_eq!(run.result(0x20), Some(FunctionResult::Complete));
        assert_eq!(run.result(0x40), None);
    }
}
