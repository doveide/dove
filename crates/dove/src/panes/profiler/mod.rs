//! The profiler (frame 12720): a flame graph pane ([`flame`]), the top
//! functions ([`top`]) and the hot source of the selected function
//! ([`source`]), over [`Profiler`], the app's one profiling session.
//!
//! Recording is universal (see `dove_profile::record`): samply for any
//! native program, py-spy for Python, dotnet-trace for .NET, Go's own
//! profiler for Go tests and services. Missing recorders install on demand
//! with a visible, cancellable progress row. On Windows an elevated dove
//! records through ETW with its own xperf; otherwise samply asks Windows
//! for administrator approval, and the pane says so while Windows asks.
//! A failure says what happened in a sentence, with the recorder's output
//! folded away beneath it.

pub mod flame;
pub mod source;
pub mod top;

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dove_build::{BuildEvent, BuildHandle, Job, Plan, System};
use dove_profile::{
    Profile,
    analysis::{self, CallTree, Filter, FuncStat, ROOT, StackWeights},
    record::{self, Backend, Event, Failure, Recording, Target},
    tools::{self, Tool},
};
use gpui_kit::component::dock::register_panel;
use gpui_kit::*;

use crate::panes::{PaneDeps, build};

/// How often a recording's output is read.
const POLL: Duration = Duration::from_millis(100);
/// Output lines kept for the recording view.
const MAX_LINES: usize = 200;
/// Timeline buckets.
const TIMELINE_BUCKETS: usize = 240;
/// How long a `net/http/pprof` endpoint is recorded.
pub const PPROF_SECONDS: u32 = 30;

/// What was asked for, so Record again can ask again.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// The selected Run configuration, built first.
    Run,
    /// The project's tests.
    Tests { dir: PathBuf },
    /// A command (a test the test explorer picked).
    Command(Target),
    Attach { pid: u32, name: String },
    Pprof { endpoint: String },
}

/// Where the session is.
#[derive(Clone, Debug)]
pub enum Phase {
    /// Nothing recorded or opened yet.
    Idle,
    /// Choosing a process to attach to.
    Picking,
    /// Installing a recorder.
    Installing {
        tool: Tool,
        /// 0..=1 when the size is known.
        fraction: Option<f32>,
        line: SharedString,
    },
    /// Building what is about to be profiled.
    Building { label: SharedString },
    Recording {
        label: SharedString,
        backend: Backend,
        started: Instant,
        /// Windows has not yet approved samply's elevated helper.
        awaiting_approval: bool,
        processing: bool,
        /// It records until stopped (an attached process).
        until_stopped: bool,
    },
    Loading { path: PathBuf },
    Failed {
        title: SharedString,
        /// What happened and what to do, in a sentence or two (the
        /// recorder's output is [`Profiler::lines`]).
        guidance: SharedString,
        /// About rights the user can grant (administrator, perf events).
        permission: bool,
        /// The recorder to install for it to work.
        missing: Option<Tool>,
        /// A page that helps: link text and URL.
        help: Option<(&'static str, &'static str)>,
    },
    Ready,
}

/// How the profile pane draws it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Icicle,
    Flame,
    /// The call tree as a table, top down or bottom up.
    Top,
    /// The flame graph coloured by the change from the previous run.
    Diff,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Icicle, Mode::Flame, Mode::Top, Mode::Diff];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Icicle => "Icicle",
            Mode::Flame => "Flame",
            Mode::Top => "Top",
            Mode::Diff => "Diff",
        }
    }
}

/// A profile read from disk.
pub struct Loaded {
    pub profile: Arc<Profile>,
    pub path: PathBuf,
    /// CPU over time, relative to the busiest moment.
    pub timeline: Vec<f32>,
    /// Frames carry source lines.
    pub has_lines: bool,
    /// What recorded it (the target, or the file name).
    pub label: SharedString,
}

/// What the panes draw for the samples in view.
pub struct View {
    pub weights: StackWeights,
    pub tree: CallTree,
    pub bottom_up: CallTree,
    /// Heaviest self time first.
    pub stats: Vec<FuncStat>,
    /// Per function: whether it matches the search.
    pub matches: Vec<bool>,
    /// The weight of samples with a match.
    pub matched: f64,
    /// Per function name: its share now minus its share in the baseline.
    pub diff: Option<HashMap<String, f64>>,
}

impl View {
    pub fn stat(&self, func: u32) -> Option<&FuncStat> {
        self.stats.iter().find(|stat| stat.func == func)
    }
}

pub struct Profiler {
    root: PathBuf,
    pub phase: Phase,
    /// The recorder's output, newest last.
    pub lines: VecDeque<SharedString>,
    pub loaded: Option<Rc<Loaded>>,
    pub view: Option<Rc<View>>,
    /// The profile Diff compares against, and its shares by name.
    pub baseline: Option<(Rc<Loaded>, Rc<HashMap<String, f64>>)>,
    pub mode: Mode,
    /// The time range of the timeline in view (nanoseconds).
    pub range: Option<(f64, f64)>,
    pub search: String,
    /// The selected function: the source pane shows it.
    pub selected: Option<u32>,
    /// The zoomed node's function path (it survives re-filtering).
    pub focus: Vec<u32>,
    /// The Top view: bottom up rather than top down.
    pub bottom_up: bool,
    last: Option<Request>,
    recording: Option<Recording>,
    install_cancel: Option<Arc<AtomicBool>>,
    prelude: Option<BuildHandle>,
    pending_run: Option<u64>,
    task: Option<Task<()>>,
    view_task: Option<Task<()>>,
    view_generation: u64,
    _subscriptions: Vec<Subscription>,
}

struct ProfilerGlobal(Entity<Profiler>);

impl Global for ProfilerGlobal {}

/// The app's profiler (created on first use).
pub fn store(cx: &mut App) -> Entity<Profiler> {
    if let Some(store) = cx.try_global::<ProfilerGlobal>() {
        return store.0.clone();
    }
    let store = cx.new(Profiler::new);
    cx.set_global(ProfilerGlobal(store.clone()));
    store
}

/// The loaded profile's file name ("cpu-30s.pb.gz"): the Profiler view's
/// crumb.
pub fn loaded_file(cx: &App) -> Option<String> {
    let profiler = cx.try_global::<ProfilerGlobal>()?.0.read(cx);
    let name = profiler.loaded.as_ref()?.path.file_name()?;
    Some(name.to_string_lossy().into_owned())
}

/// Register the panes so saved layouts restore them.
pub fn register(cx: &mut App) {
    register_panel(cx, flame::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        gpui_kit::component::dock::panel_handle(cx.new(|cx| flame::ProfilePanel::new(deps, window, cx)))
    });
    register_panel(cx, top::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        gpui_kit::component::dock::panel_handle(cx.new(|cx| top::TopFunctionsPanel::new(deps, window, cx)))
    });
    register_panel(cx, source::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        gpui_kit::component::dock::panel_handle(cx.new(|cx| source::HotSourcePanel::new(deps, window, cx)))
    });
}

/// Profile the selected Run configuration (building it first).
pub fn profile_run(root: PathBuf, cx: &mut App) {
    store(cx).update(cx, |profiler, cx| profiler.request(root, Request::Run, cx));
}

/// Profile the project's tests (Go: the package of `dir`).
pub fn profile_tests(root: PathBuf, dir: PathBuf, cx: &mut App) {
    store(cx).update(cx, |profiler, cx| profiler.request(root, Request::Tests { dir }, cx));
}

/// Profile `program args` run in `cwd` (a single test, a script).
pub fn profile_command(root: PathBuf, program: PathBuf, args: Vec<String>, cwd: PathBuf, cx: &mut App) {
    let target = Target::Launch { program, args, cwd };
    store(cx).update(cx, |profiler, cx| profiler.request(root, Request::Command(target), cx));
}

/// Show the process picker in the profile pane.
pub fn pick_process(root: PathBuf, cx: &mut App) {
    store(cx).update(cx, |profiler, cx| {
        profiler.root = root;
        profiler.cancel(cx);
        profiler.phase = Phase::Picking;
        cx.notify();
    });
}

/// Open a profile file.
pub fn open_profile(path: PathBuf, cx: &mut App) {
    store(cx).update(cx, |profiler, cx| {
        profiler.cancel(cx);
        profiler.load(path, None, cx);
    });
}

impl Profiler {
    fn new(cx: &mut Context<Self>) -> Self {
        let builds = build::builds(cx);
        let subscriptions = vec![cx.subscribe(&builds, |this: &mut Self, _, event: &build::BuildsEvent, cx| {
            let build::BuildsEvent::Finished { run, success, .. } = *event;
            this.build_finished(run, success, cx);
        })];
        Self {
            root: PathBuf::new(),
            phase: Phase::Idle,
            lines: VecDeque::new(),
            loaded: None,
            view: None,
            baseline: None,
            mode: Mode::default(),
            range: None,
            search: String::new(),
            selected: None,
            focus: Vec::new(),
            bottom_up: false,
            last: None,
            recording: None,
            install_cancel: None,
            prelude: None,
            pending_run: None,
            task: None,
            view_task: None,
            view_generation: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether something is being installed, built or recorded.
    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Installing { .. } | Phase::Building { .. } | Phase::Recording { .. } | Phase::Loading { .. }
        )
    }

    /// Whether Record again has something to repeat.
    pub fn can_record_again(&self) -> bool {
        self.last.is_some()
    }

    /// What Record again would do ("hot.exe", "go test store").
    pub fn last_label(&self) -> Option<String> {
        Some(match self.last.as_ref()? {
            Request::Run => "the run configuration".into(),
            Request::Tests { .. } => "the tests".into(),
            Request::Command(target) => target.label(),
            Request::Attach { name, pid } => format!("{name} · pid {pid}"),
            Request::Pprof { endpoint } => endpoint.clone(),
        })
    }

    fn push_line(&mut self, line: impl Into<SharedString>) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line.into());
    }

    fn fail(&mut self, failure: &Failure, cx: &mut Context<Self>) {
        self.phase = if *failure == Failure::Cancelled {
            if self.loaded.is_some() { Phase::Ready } else { Phase::Idle }
        } else {
            Phase::Failed {
                title: failure.title().into(),
                guidance: failure.guidance().into(),
                permission: failure.is_permission(),
                missing: None,
                help: failure.help(),
            }
        };
        cx.notify();
    }

    fn fail_with(&mut self, title: impl Into<SharedString>, guidance: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.phase = Phase::Failed {
            title: title.into(),
            guidance: guidance.into(),
            permission: false,
            missing: None,
            help: None,
        };
        cx.notify();
    }

    /// Start what `request` asks for, abandoning anything in progress.
    pub fn request(&mut self, root: PathBuf, request: Request, cx: &mut Context<Self>) {
        self.cancel(cx);
        self.root = root.clone();
        self.lines.clear();
        self.last = Some(request.clone());
        match request {
            Request::Run => match build::build_for_run(root, cx) {
                Ok(run) => {
                    self.pending_run = Some(run);
                    self.phase = Phase::Building {
                        label: "Building the run configuration".into(),
                    };
                    cx.notify();
                }
                Err(message) => self.fail_with("Nothing to profile", message, cx),
            },
            Request::Tests { dir } => self.profile_tests(root, dir, cx),
            Request::Command(target) => self.begin(target, cx),
            Request::Attach { pid, name } => self.begin(Target::Attach { pid, name }, cx),
            Request::Pprof { endpoint } => self.begin(
                Target::GoHttp {
                    url: endpoint,
                    seconds: PPROF_SECONDS,
                },
                cx,
            ),
        }
    }

    /// Ask again for what was last asked for.
    pub fn record_again(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.last.clone() {
            let root = self.root.clone();
            self.request(root, request, cx);
        }
    }

    /// Stop recording and keep what was recorded.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(recording) = &self.recording {
            recording.stop();
            if let Phase::Recording { processing, .. } = &mut self.phase {
                *processing = true;
            }
            cx.notify();
        }
    }

    /// Abandon whatever is in progress.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.install_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        if let Some(recording) = self.recording.take() {
            recording.cancel();
        }
        if let Some(prelude) = self.prelude.take() {
            prelude.stop();
        }
        if self.pending_run.take().is_some() {
            build::stop(cx);
        }
        self.task = None;
        if self.is_busy() || matches!(self.phase, Phase::Picking) {
            self.phase = if self.loaded.is_some() { Phase::Ready } else { Phase::Idle };
        }
        cx.notify();
    }

    /// Back from a failure (or the picker) to the profile, or the start.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.phase = if self.loaded.is_some() { Phase::Ready } else { Phase::Idle };
        cx.notify();
    }

    fn build_finished(&mut self, run: u64, success: bool, cx: &mut Context<Self>) {
        if self.pending_run != Some(run) {
            return;
        }
        self.pending_run = None;
        if !success {
            self.fail_with(
                "The build failed",
                "Fix the problems the build reported, then record again.",
                cx,
            );
            return;
        }
        match build::run_command(cx) {
            Ok(command) => self.begin(
                Target::Launch {
                    program: command.program,
                    args: command.args,
                    cwd: command.cwd,
                },
                cx,
            ),
            Err(message) => self.fail_with("Nothing to profile", message, cx),
        }
    }

    /// Tests: Go's own profiler for a Go package; otherwise the project's
    /// test command under samply, after building what it needs (so the
    /// profile is the tests, not the compiler).
    fn profile_tests(&mut self, root: PathBuf, dir: PathBuf, cx: &mut Context<Self>) {
        self.phase = Phase::Building {
            label: "Finding the tests".into(),
        };
        cx.notify();
        let detect = cx.background_executor().spawn(async move {
            let project = dove_build::detect(&root).ok_or_else(|| format!("No build system found in {}", root.display()))?;
            if project.system == System::Go {
                return Ok((None, Target::GoTest { dir, run: None }));
            }
            let plan = project.plan(Job::Test)?;
            let mut steps = plan.steps;
            let last = steps.pop().ok_or("The project has no test command")?;
            // cargo builds the tests as part of `cargo test`: build them first.
            if last.program.file_stem().is_some_and(|stem| stem == "cargo") && last.args.first().is_some_and(|arg| arg == "test")
            {
                let mut build = last.clone();
                build.args.push("--no-run".into());
                build.display = format!("{} --no-run", build.display);
                steps.push(build);
            }
            let target = Target::Launch {
                program: last.program,
                args: last.args,
                cwd: last.cwd,
            };
            let prelude = (!steps.is_empty()).then(|| Plan {
                job: Job::Build,
                command: steps.iter().map(|step| step.display.clone()).collect::<Vec<_>>().join(" && "),
                steps,
            });
            Ok::<_, String>((prelude, target))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (prelude, target) = match detect.await {
                Ok(found) => found,
                Err(message) => {
                    let _ = this.update(cx, |this, cx| this.fail_with("Nothing to profile", message, cx));
                    return;
                }
            };
            let Some(prelude) = prelude else {
                let _ = this.update(cx, |this, cx| this.begin(target, cx));
                return;
            };
            let Ok(events) = this.update(cx, |this, cx| {
                this.phase = Phase::Building {
                    label: format!("Building the tests: {}", prelude.command).into(),
                };
                cx.notify();
                let handle = dove_build::spawn(prelude);
                let events = handle.events.clone();
                this.prelude = Some(handle);
                events
            }) else {
                return;
            };
            while let Ok(event) = events.recv().await {
                let done = match event {
                    BuildEvent::Line(line) => {
                        let line = dove_build::ansi::strip(&line);
                        let _ = this.update(cx, |this, cx| {
                            this.push_line(line);
                            cx.notify();
                        });
                        None
                    }
                    BuildEvent::Finished { success, .. } => Some(success),
                    _ => None,
                };
                if let Some(success) = done {
                    let _ = this.update(cx, |this, cx| {
                        this.prelude = None;
                        if success {
                            this.begin(target.clone(), cx);
                        } else {
                            this.fail_with(
                                "Building the tests failed",
                                "The build stopped with errors, so there is nothing to profile yet. Fix what it \
                                 reports in the output below, then record again.",
                                cx,
                            );
                        }
                    });
                    return;
                }
            }
        }));
    }

    /// Record `target`: pick the recorder, install what it needs that is
    /// missing, record.
    fn begin(&mut self, target: Target, cx: &mut Context<Self>) {
        let label: SharedString = target.label().into();
        self.phase = Phase::Building {
            label: format!("Preparing to profile {label}").into(),
        };
        cx.notify();
        let pick_target = target.clone();
        let pick = cx.background_executor().spawn(async move {
            let backend = record::backend_for(&pick_target, |tool| tool.find().is_some());
            let tool = backend.tool().and_then(Tool::find);
            let missing: Vec<Tool> = backend
                .tools()
                .into_iter()
                .filter(|needed| if Some(*needed) == backend.tool() { tool.is_none() } else { needed.find().is_none() })
                .collect();
            (backend, tool, missing)
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let (backend, mut tool, missing) = pick.await;
            for needed in missing {
                let plan = match tools::Tool::install_plan(needed) {
                    Ok(plan) => plan,
                    Err(reason) => {
                        let _ = this.update(cx, |this, cx| {
                            this.phase = Phase::Failed {
                                title: format!("Profiling this needs {}", needed.name()).into(),
                                guidance: reason.into(),
                                permission: false,
                                missing: Some(needed),
                                help: None,
                            };
                            cx.notify();
                        });
                        return;
                    }
                };
                let cancel = Arc::new(AtomicBool::new(false));
                let (sender, progress) = smol::channel::unbounded::<tools::Progress>();
                let _ = this.update(cx, |this, cx| {
                    this.install_cancel = Some(cancel.clone());
                    this.phase = Phase::Installing {
                        tool: needed,
                        fraction: None,
                        line: plan.into(),
                    };
                    cx.notify();
                });
                let install = cx.background_executor().spawn(async move {
                    tools::install(needed, &|step| { let _ = sender.send_blocking(step); }, &cancel)
                });
                while let Ok(step) = progress.recv().await {
                    let _ = this.update(cx, |this, cx| {
                        if let Phase::Installing { fraction, line, .. } = &mut this.phase {
                            match step {
                                tools::Progress::Download { done, total } => {
                                    *fraction = total.map(|total| (done as f32 / total.max(1) as f32).min(1.));
                                    *line = format!("Downloading {} · {:.1} MB", needed.name(), done as f64 / 1e6).into();
                                }
                                tools::Progress::Line(text) => *line = text.into(),
                            }
                            cx.notify();
                        }
                    });
                }
                match install.await {
                    Ok(path) => {
                        if Some(needed) == backend.tool() {
                            tool = Some(path);
                        }
                    }
                    Err(message) => {
                        let _ = this.update(cx, |this, cx| {
                            this.install_cancel = None;
                            if message == "Cancelled" {
                                this.fail(&Failure::Cancelled, cx);
                            } else {
                                this.fail_with(format!("Installing {} failed", needed.name()), message, cx);
                            }
                        });
                        return;
                    }
                }
                let _ = this.update(cx, |this, _| this.install_cancel = None);
            }
            let _ = this.update(cx, |this, cx| this.record(target, backend, tool, cx));
        }));
    }

    fn record(&mut self, target: Target, backend: Backend, tool: Option<PathBuf>, cx: &mut Context<Self>) {
        let out_dir = profiles_dir(&self.root);
        let recording = match record::start(&target, backend, tool.as_deref(), &out_dir) {
            Ok(recording) => recording,
            Err(failure) => return self.fail(&failure, cx),
        };
        let until_stopped = matches!(target, Target::Attach { .. });
        self.phase = Phase::Recording {
            label: target.label().into(),
            backend,
            started: Instant::now(),
            // samply on Windows waits for the user to approve its elevated
            // helper; it says when recording started.
            awaiting_approval: backend == Backend::Samply && cfg!(windows) && !dove_profile::sys::is_elevated(),
            processing: false,
            until_stopped,
        };
        self.recording = Some(recording);
        cx.notify();
        self.task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let Ok(done) = this.update(cx, |this, cx| this.poll(cx)) else {
                    return;
                };
                if done {
                    return;
                }
            }
        }));
    }

    /// Read what the recording reported; whether it finished.
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(recording) = &self.recording else {
            return true;
        };
        let mut finished = None;
        while let Ok(event) = recording.events.try_recv() {
            match event {
                Event::Line(line) => {
                    if self.lines.len() == MAX_LINES {
                        self.lines.pop_front();
                    }
                    self.lines.push_back(line.into());
                }
                Event::Recording => {
                    if let Phase::Recording { awaiting_approval, started, .. } = &mut self.phase {
                        *awaiting_approval = false;
                        *started = Instant::now();
                    }
                }
                Event::Processing => {
                    if let Phase::Recording { processing, .. } = &mut self.phase {
                        *processing = true;
                    }
                }
                Event::Finished(result) => {
                    finished = Some(result);
                    break;
                }
            }
        }
        let label = match &self.phase {
            Phase::Recording { label, .. } => Some(label.clone()),
            _ => None,
        };
        cx.notify();
        match finished {
            None => false,
            Some(result) => {
                self.recording = None;
                match result {
                    Ok(path) => self.load(path, label, cx),
                    Err(failure) => self.fail(&failure, cx),
                }
                true
            }
        }
    }

    /// Read the profile at `path` (in the background) and show it.
    fn load(&mut self, path: PathBuf, label: Option<SharedString>, cx: &mut Context<Self>) {
        self.phase = Phase::Loading { path: path.clone() };
        cx.notify();
        let read_path = path.clone();
        let read = cx.background_executor().spawn(async move {
            let profile = dove_profile::load(&read_path)?;
            let timeline = analysis::timeline(&profile, TIMELINE_BUCKETS, None);
            let has_lines = dove_profile::has_lines(&profile);
            Ok::<_, String>((profile, timeline, has_lines))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((profile, timeline, has_lines)) => {
                    let label = label.unwrap_or_else(|| {
                        path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into()
                    });
                    this.show(
                        Loaded {
                            profile: Arc::new(profile),
                            path,
                            timeline,
                            has_lines,
                            label,
                        },
                        cx,
                    );
                }
                Err(message) => this.fail_with("Could not read the profile", message, cx),
            });
        }));
    }

    fn show(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        // The run before becomes what Diff compares against.
        if let Some(previous) = self.loaded.take() {
            self.set_baseline(previous);
        }
        publish_hot_samples(&loaded, cx);
        self.loaded = Some(Rc::new(loaded));
        self.phase = Phase::Ready;
        self.range = None;
        self.focus.clear();
        self.selected = None;
        self.view = None;
        self.refresh(cx);
    }

    fn set_baseline(&mut self, baseline: Rc<Loaded>) {
        let weights = StackWeights::new(&baseline.profile, &Filter::default());
        let shares = analysis::shares_by_name(&baseline.profile, &weights);
        self.baseline = Some((baseline, Rc::new(shares)));
    }

    /// Compare with the profile at `path` instead of the previous run.
    pub fn compare_with(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = cx.background_executor().spawn(async move { dove_profile::load(&path).map(|profile| (profile, path)) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok((profile, path)) => {
                    let label = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    this.set_baseline(Rc::new(Loaded {
                        timeline: Vec::new(),
                        has_lines: false,
                        profile: Arc::new(profile),
                        path,
                        label: label.into(),
                    }));
                    this.mode = Mode::Diff;
                    this.refresh(cx);
                }
                Err(message) => this.fail_with("Could not read the profile to compare with", message, cx),
            });
        })
        .detach();
    }

    /// Recompute the view (in the background) after the profile, the range,
    /// the search or the baseline changed.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.clone() else {
            return;
        };
        self.view_generation += 1;
        let generation = self.view_generation;
        let profile = loaded.profile.clone();
        let filter = Filter {
            range: self.range,
            thread: None,
        };
        let search = self.search.clone();
        let baseline = self.baseline.as_ref().map(|(_, shares)| shares.as_ref().clone());
        let compute = cx.background_executor().spawn(async move {
            let weights = StackWeights::new(&profile, &filter);
            let tree = CallTree::top_down(&profile, &weights);
            let bottom_up = CallTree::bottom_up(&profile, &weights);
            let stats = analysis::func_stats(&profile, &weights);
            let matches = analysis::search(&profile, &search);
            let matched = if search.trim().is_empty() {
                0.
            } else {
                analysis::matched_weight(&profile, &weights, &matches)
            };
            let diff = baseline.map(|baseline| {
                let now = analysis::shares_by_name(&profile, &weights);
                let mut diff: HashMap<String, f64> = HashMap::new();
                for (name, share) in &now {
                    diff.insert(name.clone(), share - baseline.get(name).copied().unwrap_or(0.));
                }
                for (name, share) in &baseline {
                    diff.entry(name.clone()).or_insert(-share);
                }
                diff
            });
            View {
                weights,
                tree,
                bottom_up,
                stats,
                matches,
                matched,
                diff,
            }
        });
        self.view_task = Some(cx.spawn(async move |this, cx| {
            let view = compute.await;
            let _ = this.update(cx, |this, cx| {
                if this.view_generation != generation {
                    return;
                }
                if this.selected.is_none() {
                    this.selected = view.stats.first().map(|stat| stat.func);
                }
                this.view = Some(Rc::new(view));
                cx.notify();
            });
        }));
    }

    pub fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode != mode {
            self.mode = mode;
            cx.notify();
        }
    }

    pub fn set_range(&mut self, range: Option<(f64, f64)>, cx: &mut Context<Self>) {
        let range = range.filter(|(start, end)| end - start > 0.);
        if self.range != range {
            self.range = range;
            self.refresh(cx);
        }
    }

    pub fn set_search(&mut self, search: String, cx: &mut Context<Self>) {
        if self.search != search {
            self.search = search;
            self.refresh(cx);
        }
    }

    pub fn select(&mut self, func: Option<u32>, cx: &mut Context<Self>) {
        if self.selected != func {
            self.selected = func;
            cx.notify();
        }
    }

    /// Zoom the flame graph to `node` of the current tree.
    pub fn zoom(&mut self, node: u32, cx: &mut Context<Self>) {
        let Some(view) = &self.view else {
            return;
        };
        self.focus = view.tree.func_path(node);
        cx.notify();
    }

    /// The zoomed node in the current tree (the root when the path is gone).
    pub fn focus_node(&self) -> u32 {
        self.view
            .as_ref()
            .and_then(|view| view.tree.find_path(&self.focus))
            .unwrap_or(ROOT)
    }

    pub fn set_bottom_up(&mut self, bottom_up: bool, cx: &mut Context<Self>) {
        if self.bottom_up != bottom_up {
            self.bottom_up = bottom_up;
            cx.notify();
        }
    }

    /// The selected function's name.
    pub fn selected_name(&self) -> Option<&str> {
        let loaded = self.loaded.as_ref()?;
        Some(&loaded.profile.funcs[self.selected? as usize].name)
    }

    /// "cpu · 30 s · orders api" for the pane header.
    pub fn meta(&self) -> Option<String> {
        let loaded = self.loaded.as_ref()?;
        let profile = &loaded.profile;
        let duration = match self.range {
            Some((start, end)) => format!("{} of {}", analysis::format_time(end - start), analysis::format_time(profile.duration)),
            None => analysis::format_time(profile.duration),
        };
        Some(format!("{} · {duration} · {}", profile.kind, loaded.label))
    }
}

/// Where recordings are kept: the project's `.dove/profiles`, else dove's
/// data folder.
fn profiles_dir(root: &Path) -> PathBuf {
    if root.as_os_str().is_empty() || !root.is_dir() {
        return dove_home::data_local_dir().unwrap_or_else(std::env::temp_dir).join("dove").join("profiles");
    }
    root.join(".dove").join("profiles")
}

/// Give the disassembly the instructions samples landed on (native
/// profiles only).
fn publish_hot_samples(loaded: &Loaded, cx: &mut App) {
    use std::collections::BTreeMap;

    use dove_disasm::{HotSamples, ModuleHits};

    let profile = &loaded.profile;
    let weights = StackWeights::new(profile, &Filter::default());
    let hits = analysis::leaf_addresses(profile, &weights);
    let interval = if profile.interval > 0. { profile.interval } else { 1. };
    let total = profile.samples.len() as u64;
    let mut modules: Vec<ModuleHits> = Vec::new();
    for (module, address, weight) in hits {
        let Some(path) = profile.modules[module as usize].path.clone() else {
            continue;
        };
        let samples = (weight / interval).round().max(1.) as u64;
        match modules.iter_mut().find(|hits| hits.module == path) {
            Some(hits) => *hits.rva_samples.entry(address).or_insert(0) += samples,
            None => modules.push(ModuleHits {
                module: path,
                rva_samples: BTreeMap::from([(address, samples)]),
                total,
            }),
        }
    }
    if modules.is_empty() {
        crate::panes::disasm::clear_hot(cx);
        return;
    }
    let source = profile.source.map_or("profile", |source| source.label());
    crate::panes::disasm::publish_hot(
        HotSamples {
            label: format!("{source} · {} samples", short_count(total)),
            modules,
        },
        cx,
    );
}

/// "821", "12.4k", "1.2M".
pub fn short_count(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{:.1}k", count as f64 / 1e3),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}
