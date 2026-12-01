//! [`TestStore`], the app's test explorer state: the projects the runners
//! found in the workspace folder, the tests discovery listed for each, what
//! the last runs reported, and the runs in progress (streamed in live).
//!
//! Failures with a location and compile errors from test builds go to the
//! problem store under [`TESTS_ORIGIN`], so file panes mark the failing line.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_build::{Diagnostic, Severity};
use dove_tests::{
    CustomConfig, Kind, Outcome, Project, RunHandle, Selection, TestCase, TestEvent, TestResult,
    tree::{self, PackageNode, State},
};
use gpui_kit::*;

use super::format;
use crate::{
    panes::problems,
    settings::{self, Settings},
};

/// Where test failures and test build errors are filed in the problem store.
pub const TESTS_ORIGIN: &str = "tests";

/// Raw output lines kept per project; older ones are dropped.
const MAX_LOG: usize = 20_000;
/// Events applied per update, so a flood of output still lets frames through.
const BATCH: usize = 512;
/// How often the elapsed time counts up while tests run.
const TICK: Duration = Duration::from_millis(100);

/// Where discovery of a project stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovering {
    Running,
    Ready,
    Failed(SharedString),
}

/// One project and its tests.
pub struct ProjectEntry {
    pub project: Project,
    /// [`Project::key`].
    pub key: String,
    pub cases: Vec<TestCase>,
    index: HashMap<String, usize>,
    pub packages: Vec<PackageNode>,
    pub states: Vec<State>,
    pub results: Vec<Option<Arc<TestResult>>>,
    pub discovery: Discovering,
    /// The last run's raw output.
    pub log: Vec<SharedString>,
    /// The last run's command(s), for the log's header.
    pub command: Option<SharedString>,
    /// Whether a run of this project is in progress.
    pub running: bool,
    /// The last run's time, once it ended.
    pub duration: Option<Duration>,
}

impl ProjectEntry {
    fn new(project: Project) -> Self {
        Self {
            key: project.key(),
            project,
            cases: Vec::new(),
            index: HashMap::new(),
            packages: Vec::new(),
            states: Vec::new(),
            results: Vec::new(),
            discovery: Discovering::Running,
            log: Vec::new(),
            command: None,
            running: false,
            duration: None,
        }
    }

    pub fn case(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// Take in what discovery listed, keeping what earlier runs said about
    /// tests that are still there.
    fn set_cases(&mut self, cases: Vec<TestCase>) {
        let old: HashMap<String, (State, Option<Arc<TestResult>>)> = self
            .cases
            .drain(..)
            .zip(self.states.drain(..).zip(self.results.drain(..)))
            .map(|(case, (state, result))| (case.id, (state, result)))
            .collect();
        let mut seen = HashSet::with_capacity(cases.len());
        for case in cases {
            if !seen.insert(case.id.clone()) {
                continue;
            }
            let (state, result) = old.get(&case.id).cloned().unwrap_or_default();
            self.cases.push(case);
            self.states.push(state);
            self.results.push(result);
        }
        self.reindex();
    }

    fn add_case(&mut self, case: TestCase) -> usize {
        if let Some(ix) = self.case(&case.id) {
            return ix;
        }
        self.index.insert(case.id.clone(), self.cases.len());
        self.cases.push(case);
        self.states.push(State::NotRun);
        self.results.push(None);
        self.packages = tree::build(&self.cases);
        self.cases.len() - 1
    }

    fn reindex(&mut self) {
        self.index = self.cases.iter().enumerate().map(|(ix, case)| (case.id.clone(), ix)).collect();
        self.packages = tree::build(&self.cases);
    }

    fn push_log(&mut self, line: String) {
        if self.log.len() >= MAX_LOG {
            self.log.drain(..MAX_LOG / 10);
        }
        self.log.push(line.into());
    }
}

/// What the explorer and the detail pane point at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selected {
    /// A test: its project's key and its id.
    Case { project: String, id: String },
    /// A project (its run log).
    Project { project: String },
}

/// Which tests a run covers.
#[derive(Clone, Debug)]
pub enum Request {
    /// Every test of every project.
    All,
    /// The tests that failed last time.
    Failed,
    /// Every test of one project (by key).
    Project(String),
    /// These tests of one project (by key and ids).
    Cases(String, Vec<String>),
}

/// A run of one project.
struct ActiveRun {
    key: String,
    handle: Option<Arc<RunHandle>>,
    /// What each test it covers stood at before, to go back to for those
    /// it never reports on (a stopped run, a build failure).
    previous: HashMap<usize, State>,
    reported: HashSet<usize>,
    _task: Task<()>,
}

/// What the store tells the workspace.
#[derive(Clone, Copy, Debug)]
pub enum TestsEvent {
    /// Every run of a session ended; `failed` tests failed.
    Finished { failed: u32 },
}

impl EventEmitter<TestsEvent> for TestStore {}

#[derive(Default)]
pub struct TestStore {
    root: Option<PathBuf>,
    pub projects: Vec<ProjectEntry>,
    /// Looking for projects.
    detecting: bool,
    runs: Vec<ActiveRun>,
    /// When the run session started and how many tests it covers (0 when
    /// unknown up front, as for custom commands) and has finished.
    started: Option<Instant>,
    planned: u32,
    done: u32,
    /// How long the last session took.
    pub last_duration: Option<Duration>,
    pub selected: Option<Selected>,
    /// Watch mode: saving a file reruns its project's tests.
    pub watch: bool,
    last_request: Option<Request>,
    /// A run asked for while discovery was still listing tests, started
    /// once it is done.
    pending: Option<Request>,
    /// Counts discoveries, so a stale one is dropped.
    generation: u64,
    detect_task: Option<Task<()>>,
    discover_tasks: Vec<Task<()>>,
    ticker: Option<Task<()>>,
}

struct StoreGlobal(Entity<TestStore>);

impl Global for StoreGlobal {}

/// The app's test store (created on first use).
pub fn store(cx: &mut App) -> Entity<TestStore> {
    if let Some(store) = cx.try_global::<StoreGlobal>() {
        return store.0.clone();
    }
    let store = cx.new(|_| TestStore::default());
    cx.set_global(StoreGlobal(store.clone()));
    store
}

/// The store, when one exists.
pub fn read_store(cx: &App) -> Option<&TestStore> {
    cx.try_global::<StoreGlobal>().map(|store| store.0.read(cx))
}

/// How many tests failed in the last runs (the flight bar's Tests badge).
pub fn failed_count(cx: &App) -> usize {
    read_store(cx).map_or(0, |store| store.counts().failed as usize)
}

/// Whether tests are running (the flight bar's Tests chip lights).
pub fn is_running(cx: &App) -> bool {
    read_store(cx).is_some_and(TestStore::is_running)
}

/// A file was saved: in watch mode, run the tests of the project holding it
/// again.
pub fn file_saved(path: &Path, cx: &mut App) {
    let Some(store) = cx.try_global::<StoreGlobal>().map(|store| store.0.clone()) else {
        return;
    };
    store.update(cx, |store, cx| {
        if !store.watch {
            return;
        }
        let keys: Vec<String> = store
            .projects
            .iter()
            .filter(|entry| path.starts_with(&entry.project.root))
            .map(|entry| entry.key.clone())
            .collect();
        // The innermost project's tests: a Go module inside a cargo
        // workspace folder reruns Go's.
        if let Some(key) = keys.into_iter().max_by_key(|key| key.len()) {
            store.run(Request::Project(key), cx);
        }
    });
}

/// Totals over every project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
}

impl TestStore {
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn is_detecting(&self) -> bool {
        self.detecting
    }

    pub fn is_discovering(&self) -> bool {
        self.detecting || self.projects.iter().any(|entry| entry.discovery == Discovering::Running)
    }

    pub fn is_running(&self) -> bool {
        !self.runs.is_empty()
    }

    pub fn entry(&self, key: &str) -> Option<&ProjectEntry> {
        self.projects.iter().find(|entry| entry.key == key)
    }

    fn entry_ix(&self, key: &str) -> Option<usize> {
        self.projects.iter().position(|entry| entry.key == key)
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for entry in &self.projects {
            for state in &entry.states {
                counts.total += 1;
                match state {
                    State::Passed => counts.passed += 1,
                    State::Failed => counts.failed += 1,
                    State::Skipped => counts.skipped += 1,
                    _ => {}
                }
            }
        }
        counts
    }

    /// Finished and planned tests of the session in progress (planned 0
    /// when not known).
    pub fn progress(&self) -> Option<(u32, u32)> {
        self.is_running().then_some((self.done, self.planned))
    }

    /// The running session's time so far, or the last one's.
    pub fn elapsed(&self) -> Option<Duration> {
        match self.started {
            Some(started) if self.is_running() => Some(started.elapsed()),
            _ => self.last_duration,
        }
    }

    /// The runner labels of the projects ("cargo test · go test · ctest").
    pub fn runner_labels(&self) -> String {
        let mut labels: Vec<&'static str> = Vec::new();
        for entry in &self.projects {
            if !labels.contains(&entry.project.label) {
                labels.push(entry.project.label);
            }
        }
        labels.join(" · ")
    }

    /// The selected test: its project and index.
    pub fn selected_case(&self) -> Option<(&ProjectEntry, usize)> {
        let Some(Selected::Case { project, id }) = &self.selected else {
            return None;
        };
        let entry = self.entry(project)?;
        Some((entry, entry.case(id)?))
    }

    pub fn select(&mut self, selected: Option<Selected>, cx: &mut Context<Self>) {
        if self.selected != selected {
            self.selected = selected;
            cx.notify();
        }
    }

    pub fn set_watch(&mut self, watch: bool, cx: &mut Context<Self>) {
        self.watch = watch;
        cx.notify();
    }

    /// Look at `root`: find its projects and their tests, unless that is the
    /// folder already shown.
    pub fn ensure_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.root.as_deref() != Some(root) {
            self.root = Some(root.to_path_buf());
            self.stop(cx);
            self.projects.clear();
            self.selected = None;
            self.last_duration = None;
            self.refresh(cx);
        }
    }

    /// Find the projects and list their tests again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.generation += 1;
        let generation = self.generation;
        self.detecting = true;
        self.discover_tasks.clear();
        cx.notify();
        let custom = custom_config(&root);
        let detect = cx
            .background_executor()
            .spawn(async move { dove_tests::detect(&root, custom.as_ref()) });
        self.detect_task = Some(cx.spawn(async move |this, cx| {
            let projects = detect.await;
            let _ = this.update(cx, |this, cx| this.detected(generation, projects, cx));
        }));
    }

    fn detected(&mut self, generation: u64, projects: Vec<Project>, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        self.detecting = false;
        let mut old: HashMap<String, ProjectEntry> =
            self.projects.drain(..).map(|entry| (entry.key.clone(), entry)).collect();
        for project in projects {
            let mut entry = old.remove(&project.key()).unwrap_or_else(|| ProjectEntry::new(project.clone()));
            entry.project = project;
            entry.discovery = Discovering::Running;
            self.projects.push(entry);
        }
        for ix in 0..self.projects.len() {
            let project = self.projects[ix].project.clone();
            let key = self.projects[ix].key.clone();
            let discover = cx
                .background_executor()
                .spawn(async move { dove_tests::runner(project.kind).discover(&project) });
            self.discover_tasks.push(cx.spawn(async move |this, cx| {
                let discovery = discover.await;
                let _ = this.update(cx, |this, cx| this.discovered(generation, &key, discovery, cx));
            }));
        }
        cx.notify();
        self.start_pending(cx);
    }

    fn discovered(
        &mut self,
        generation: u64,
        key: &str,
        discovery: Result<dove_tests::Discovery, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let Some(ix) = self.entry_ix(key) else {
            return;
        };
        let root = self.projects[ix].project.root.clone();
        match discovery {
            Ok(discovery) => {
                let entry = &mut self.projects[ix];
                entry.set_cases(discovery.cases);
                entry.discovery = Discovering::Ready;
                if !discovery.diagnostics.is_empty() {
                    problems::store(cx).update(cx, |problems, cx| {
                        problems.extend(TESTS_ORIGIN, discovery.diagnostics, &root, cx)
                    });
                }
            }
            Err(message) => {
                self.projects[ix].discovery = Discovering::Failed(message.trim().to_owned().into());
            }
        }
        cx.notify();
        self.start_pending(cx);
    }

    /// Start the run asked for during discovery, once discovery is done.
    fn start_pending(&mut self, cx: &mut Context<Self>) {
        if !self.is_discovering()
            && let Some(request) = self.pending.take()
        {
            self.run(request, cx);
        }
    }

    /// Whether a run waits for discovery to end.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Stop every run in progress.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        for run in &self.runs {
            if let Some(handle) = &run.handle {
                handle.stop();
            }
        }
        // Their `Done` events finish them; a run still planning is dropped.
        let planning: Vec<String> = self
            .runs
            .iter()
            .filter(|run| run.handle.is_none())
            .map(|run| run.key.clone())
            .collect();
        for key in planning {
            self.finish_run(&key, None, cx);
        }
        cx.notify();
    }

    /// Run the last request again (everything when nothing ran yet).
    pub fn rerun(&mut self, cx: &mut Context<Self>) {
        let request = self.last_request.clone().unwrap_or(Request::All);
        self.run(request, cx);
    }

    /// Start a run session for `request`, stopping the one in progress (or,
    /// while discovery still lists tests, once it is done).
    pub fn run(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.is_discovering() {
            self.pending = Some(request);
            cx.notify();
            return;
        }
        let targets = self.targets(&request);
        if targets.is_empty() {
            return;
        }
        for run in self.runs.drain(..) {
            if let Some(handle) = &run.handle {
                handle.stop();
            }
            if let Some(entry) = self.projects.iter_mut().find(|entry| entry.key == run.key) {
                entry.running = false;
                for (&case, &state) in &run.previous {
                    if !run.reported.contains(&case) {
                        entry.states[case] = state;
                    }
                }
            }
        }
        self.last_request = Some(request);
        problems::store(cx).update(cx, |problems, cx| problems.clear(TESTS_ORIGIN, cx));
        self.started = Some(Instant::now());
        self.planned = 0;
        self.done = 0;
        for (ix, cases) in targets {
            self.start_project(ix, cases, cx);
        }
        self.start_ticker(cx);
        cx.notify();
    }

    /// The projects a request covers, with the tests of each it selects
    /// (`None`: all of them).
    fn targets(&self, request: &Request) -> Vec<(usize, Option<Vec<usize>>)> {
        match request {
            Request::All => (0..self.projects.len()).map(|ix| (ix, None)).collect(),
            Request::Failed => self
                .projects
                .iter()
                .enumerate()
                .filter_map(|(ix, entry)| {
                    let failed: Vec<usize> = (0..entry.cases.len())
                        .filter(|&case| entry.states[case] == State::Failed)
                        .collect();
                    (!failed.is_empty()).then(|| {
                        // Custom commands can only run everything.
                        let cases = (entry.project.kind != Kind::Custom).then_some(failed);
                        (ix, cases)
                    })
                })
                .collect(),
            Request::Project(key) => self.entry_ix(key).map(|ix| vec![(ix, None)]).unwrap_or_default(),
            Request::Cases(key, ids) => self
                .entry_ix(key)
                .map(|ix| {
                    let entry = &self.projects[ix];
                    let cases: Vec<usize> = ids.iter().filter_map(|id| entry.case(id)).collect();
                    if entry.project.kind == Kind::Custom {
                        vec![(ix, None)]
                    } else if cases.is_empty() {
                        Vec::new()
                    } else {
                        vec![(ix, Some(cases))]
                    }
                })
                .unwrap_or_default(),
        }
    }

    fn start_project(&mut self, ix: usize, cases: Option<Vec<usize>>, cx: &mut Context<Self>) {
        let entry = &mut self.projects[ix];
        let key = entry.key.clone();
        let covered: Vec<usize> = cases.clone().unwrap_or_else(|| (0..entry.cases.len()).collect());
        let previous: HashMap<usize, State> = covered.iter().map(|&case| (case, entry.states[case])).collect();
        for &case in &covered {
            entry.states[case] = State::Queued;
        }
        self.planned += covered.len() as u32;
        entry.running = true;
        entry.log.clear();
        entry.duration = None;
        let project = entry.project.clone();
        let selection: Option<Vec<TestCase>> =
            cases.map(|cases| cases.iter().map(|&case| entry.cases[case].clone()).collect());
        entry.command = None;
        let plan = cx.background_executor().spawn(async move {
            let runner = dove_tests::runner(project.kind);
            match &selection {
                Some(cases) => runner.plan(&project, Selection::Cases(cases)),
                None => runner.plan(&project, Selection::All),
            }
        });
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let plan = plan.await;
            let Ok(Some(events)) = this.update(cx, |this, cx| this.begin(&task_key, plan, cx)) else {
                return;
            };
            let mut batch = Vec::with_capacity(BATCH);
            while let Ok(event) = events.recv().await {
                batch.push(event);
                while batch.len() < BATCH
                    && let Ok(event) = events.try_recv()
                {
                    batch.push(event);
                }
                if this.update(cx, |this, cx| this.apply(&task_key, &mut batch, cx)).is_err() {
                    return;
                }
            }
        });
        self.runs.push(ActiveRun {
            key,
            handle: None,
            previous,
            reported: HashSet::new(),
            _task: task,
        });
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let running = this
                    .update(cx, |this, cx| {
                        let running = this.is_running();
                        if running {
                            cx.notify();
                        }
                        running
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
    }

    /// A project's plan is ready: start it, or log why there is none.
    fn begin(
        &mut self,
        key: &str,
        plan: Result<dove_tests::RunPlan, String>,
        cx: &mut Context<Self>,
    ) -> Option<smol::channel::Receiver<TestEvent>> {
        self.runs.iter().position(|run| run.key == key)?;
        match plan {
            Ok(plan) => {
                let command = plan
                    .steps
                    .iter()
                    .map(|step| step.display())
                    .collect::<Vec<_>>()
                    .join(" && ");
                if let Some(entry) = self.projects.iter_mut().find(|entry| entry.key == key) {
                    entry.command = Some(command.into());
                }
                let handle = Arc::new(dove_tests::spawn(plan));
                let events = handle.events.clone();
                if let Some(run) = self.runs.iter_mut().find(|run| run.key == key) {
                    run.handle = Some(handle);
                }
                cx.notify();
                Some(events)
            }
            Err(message) => {
                if let Some(entry) = self.projects.iter_mut().find(|entry| entry.key == key) {
                    entry.push_log(format!("error: {message}"));
                }
                self.finish_run(key, None, cx);
                None
            }
        }
    }

    fn apply(&mut self, key: &str, batch: &mut Vec<TestEvent>, cx: &mut Context<Self>) {
        let Some(ix) = self.entry_ix(key) else {
            batch.clear();
            return;
        };
        let Some(run_ix) = self.runs.iter().position(|run| run.key == key) else {
            batch.clear();
            return;
        };
        let root = self.projects[ix].project.root.clone();
        let mut diagnostics = Vec::new();
        let mut done = None;
        let mut tree_changed = false;
        for event in batch.drain(..) {
            let entry = &mut self.projects[ix];
            let run = &mut self.runs[run_ix];
            match event {
                TestEvent::Plan { count } => {
                    // Custom commands and whole-project runs of projects
                    // whose tests appear as they run learn the count here.
                    if run.previous.is_empty() {
                        self.planned += count;
                    }
                }
                TestEvent::Started { id } => {
                    if let Some(case) = entry.case(&id) {
                        entry.states[case] = State::Running;
                    }
                }
                TestEvent::Discovered(case) => {
                    if entry.case(&case.id).is_none() {
                        entry.add_case(case);
                        tree_changed = true;
                    }
                }
                TestEvent::Finished(result) => {
                    let case = match entry.case(&result.id) {
                        Some(case) => case,
                        None => {
                            tree_changed = true;
                            entry.add_case(TestCase {
                                id: result.id.clone(),
                                package: entry.project.name.clone(),
                                module: String::new(),
                                name: result.id.clone(),
                                location: None,
                            })
                        }
                    };
                    // A later, fuller report (a run's report file) replaces
                    // an earlier one without counting twice.
                    if run.reported.insert(case) {
                        self.done += 1;
                        if !run.previous.contains_key(&case) && !run.previous.is_empty() {
                            self.planned += 1;
                        }
                    }
                    entry.states[case] = result.outcome.into();
                    if result.outcome == Outcome::Failed
                        && let Some(diagnostic) = failure_diagnostic(&entry.cases[case], &result)
                    {
                        diagnostics.push(diagnostic);
                    }
                    entry.results[case] = Some(Arc::new(result));
                }
                TestEvent::Line(line) => entry.push_log(line),
                TestEvent::Diagnostic(diagnostic) => diagnostics.push(diagnostic),
                TestEvent::Done { success, duration } => done = Some((success, duration)),
            }
        }
        if tree_changed {
            self.projects[ix].packages = tree::build(&self.projects[ix].cases);
        }
        if !diagnostics.is_empty() {
            problems::store(cx).update(cx, |problems, cx| problems.extend(TESTS_ORIGIN, diagnostics, &root, cx));
        }
        if let Some((_, duration)) = done {
            self.finish_run(key, Some(duration), cx);
        }
        cx.notify();
    }

    /// A project's run ended: tests it never reported on go back to where
    /// they stood; when it was the last run, the session ends.
    fn finish_run(&mut self, key: &str, duration: Option<Duration>, cx: &mut Context<Self>) {
        let Some(run_ix) = self.runs.iter().position(|run| run.key == key) else {
            return;
        };
        let run = self.runs.remove(run_ix);
        if let Some(entry) = self.projects.iter_mut().find(|entry| entry.key == key) {
            entry.running = false;
            entry.duration = duration;
            for (&case, &state) in &run.previous {
                if !run.reported.contains(&case) && case < entry.states.len() {
                    entry.states[case] = state;
                }
            }
        }
        if self.runs.is_empty() {
            self.last_duration = self.started.map(|started| started.elapsed());
            self.ticker = None;
            let failed = self.counts().failed;
            cx.emit(TestsEvent::Finished { failed });
        }
        cx.notify();
    }

    /// Save (or with `None`, remove) the custom test command of the
    /// workspace folder, and look for projects again.
    pub fn set_custom(&mut self, config: Option<CustomConfig>, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let mut settings = Settings::load();
        let key = settings::project_key(&root);
        match config {
            Some(config) => {
                settings.test_commands.insert(key, config);
            }
            None => {
                settings.test_commands.remove(&key);
            }
        }
        if let Err(err) = settings.save() {
            log::warn!("saving the test command: {err:#}");
        }
        self.projects.clear();
        self.refresh(cx);
    }
}

/// The custom test command saved for the folder `root`.
pub fn custom_config(root: &Path) -> Option<CustomConfig> {
    Settings::load().test_commands.get(&settings::project_key(root)).cloned()
}

/// A failed test as a problem at its failure's location: the file pane
/// marks the line with the assertion's values (`left: 9_976, right:
/// 10_000`) or the message's first line.
fn failure_diagnostic(case: &TestCase, result: &TestResult) -> Option<Diagnostic> {
    let failure = result.failure.as_ref()?;
    let location = failure.location.as_ref().or(case.location.as_ref())?;
    let message = match (&failure.actual, &failure.expected) {
        (Some(actual), Some(expected)) if !actual.contains('\n') && !expected.contains('\n') => {
            format!("{}: left: {actual}, right: {expected}", case.name)
        }
        _ => {
            let first = format::first_line(&failure.message);
            if first.is_empty() {
                format!("{} failed", case.name)
            } else {
                format!("{}: {first}", case.name)
            }
        }
    };
    Some(Diagnostic {
        path: Some(location.path.clone()),
        line: location.line,
        col: location.col,
        end: None,
        severity: Severity::Error,
        code: None,
        message,
        source: "test",
        related: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use dove_tests::{Failure, Location};

    use super::*;
    // `gpui_kit::*` brings gpui's `test`; these are plain tests.
    use core::prelude::v1::test;

    fn case(id: &str) -> TestCase {
        TestCase {
            id: id.into(),
            package: "pkg".into(),
            module: String::new(),
            name: id.into(),
            location: None,
        }
    }

    #[test]
    fn rediscovery_keeps_results_of_remaining_tests() {
        let project = Project {
            kind: Kind::Go,
            root: "/p".into(),
            name: "p".into(),
            label: "go test",
            program: "go".into(),
            base_args: Vec::new(),
            custom: None,
        };
        let mut entry = ProjectEntry::new(project);
        entry.set_cases(vec![case("a"), case("b")]);
        entry.states[1] = State::Failed;
        entry.set_cases(vec![case("b"), case("c"), case("b")]);
        assert_eq!(entry.cases.len(), 2);
        assert_eq!(entry.case("b"), Some(0));
        assert_eq!(entry.states, [State::Failed, State::NotRun]);
        assert_eq!(entry.add_case(case("c")), 1);
        assert_eq!(entry.add_case(case("d")), 2);
        assert_eq!(entry.packages[0].cases().count(), 3);
    }

    #[test]
    fn failures_become_problems_at_their_location() {
        let mut result = TestResult::new("grid::resize", Outcome::Failed);
        result.failure = Some(Failure {
            message: "assertion `left == right` failed: lost lines\n  left: 9976".into(),
            expected: Some("10000".into()),
            actual: Some("9976".into()),
            location: Some(Location::new("/p/src/grid.rs", 214, 9)),
        });
        let diagnostic = failure_diagnostic(&case("grid::resize"), &result).unwrap();
        assert_eq!(diagnostic.message, "grid::resize: left: 9976, right: 10000");
        assert_eq!((diagnostic.line, diagnostic.col), (214, 9));

        result.failure.as_mut().unwrap().expected = None;
        let diagnostic = failure_diagnostic(&case("grid::resize"), &result).unwrap();
        assert_eq!(diagnostic.message, "grid::resize: assertion `left == right` failed: lost lines");

        result.failure.as_mut().unwrap().location = None;
        assert!(failure_diagnostic(&case("grid::resize"), &result).is_none());
    }
}
