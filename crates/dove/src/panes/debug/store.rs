//! [`DebugStore`]: the app's debugger. It holds the breakpoints and
//! watches (kept per project), runs one debug session at a time through
//! dove-dap, and keeps what the panes show of it: threads, the selected
//! thread's stack, the selected frame's scopes and variables (read when
//! opened), watch values and the debug console. File panes read their
//! breakpoint marks, execution line and inline values from it.
//!
//! Starting (F5) finds the launch configuration (`.dove/launch.json`, else
//! what Run starts, else the script in front), finds its adapter (offering
//! to install a missing one, never silently), builds what Run builds, then
//! starts the session.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use dove_dap::{
    AdapterCommand, AdapterId, LaunchConfig, RequestKind, install, launch,
    process::ProcessInfo,
    protocol::{
        DataBreakpoint, EvaluateResponse, ExceptionBreakpointsFilter, OutputEvent, Scope, Source, SourceBreakpoint, StackFrame,
        StoppedEvent, Variable,
    },
    session::{Granularity, Session, SessionEvent, StartOptions, Started},
};
use gpui_kit::*;

use super::model::{BreakpointField, BreakpointKind, BreakpointSpec, Persisted, ValueKind, path_key, thread_label, value_kind};
use crate::{
    panes::{PaneDeps, build},
    project::NoticeLevel,
    settings,
    workspace::{Workspace, notify},
};

/// The console keeps this many lines.
const MAX_CONSOLE: usize = 5000;
/// Frames read per stop (deeper stacks show "N more").
const STACK_LEVELS: u32 = 64;
/// The function the Rust panic hook calls after printing the message:
/// lldb-dap stops there (see [`stop_on_panics`]).
const PANIC_FUNCTION: &str = "rust_panic";
/// Console lines looked back through for what the panic hook printed.
const PANIC_LOOKBACK: usize = 40;

/// Where a session is.
pub enum Phase {
    Idle,
    /// Finding the launch configuration and its adapter.
    Preparing,
    /// The adapter is missing: the pane offers to install it.
    NeedsAdapter {
        adapter: AdapterId,
        config: LaunchConfig,
        /// What installing does ("go install …").
        how: SharedString,
    },
    Installing {
        adapter: AdapterId,
        config: LaunchConfig,
        progress: install::Progress,
        cancel: Arc<AtomicBool>,
    },
    /// Building what Run builds (run `run` of the build runner).
    Building {
        run: u64,
        config: LaunchConfig,
        command: AdapterCommand,
    },
    Starting {
        config: LaunchConfig,
    },
    Live(Live),
    /// The last session ended (`message`: why, or how the program exited).
    Ended {
        message: SharedString,
    },
}

/// Whether the program runs or waits.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Running,
    Paused {
        /// "breakpoint", "step", "exception", "pause", "entry".
        reason: SharedString,
        /// The adapter's description or exception text, when it gave one.
        text: Option<SharedString>,
    },
}

/// An execution line in the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// Where the program stopped (yellow).
    Stop,
    /// Where it stopped on a panic (red, with the panic's card under it).
    Panic,
    /// The frame picked in the call stack, away from the stop (grey).
    Picked,
}

/// Which way a step goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Over,
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadRow {
    pub id: i64,
    pub name: SharedString,
    pub paused: bool,
}

/// A variables reference's children, as far as they are read.
#[derive(Clone, Debug)]
pub enum Children {
    Loading,
    Loaded(Vec<Variable>),
    Failed(SharedString),
}

/// A watch expression's value in the selected frame.
#[derive(Clone, Debug)]
pub enum WatchValue {
    Pending,
    Value(EvaluateResponse),
    Error(SharedString),
    /// It failed in a frame without a source (a system library's code): the
    /// adapter's reason, for the tooltip.
    Unavailable(SharedString),
}

/// Where a frame's code shows.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameCode {
    /// Its source file.
    File(PathBuf),
    /// What the adapter serves for it (`source`), written to this scratch
    /// file; `disassembly` when that is the frame's instructions (lldb-dap's
    /// for code without a source), where a step is an instruction.
    Served { path: PathBuf, disassembly: bool },
    /// Nothing: no file here and nothing served.
    Missing,
}

impl FrameCode {
    fn of(frame: &StackFrame) -> Self {
        let Some(source) = frame.source.as_ref() else { return FrameCode::Missing };
        if let Some(path) = source.file(Path::is_file) {
            return FrameCode::File(path.to_path_buf());
        }
        if source.has_reference() {
            return FrameCode::Served { path: served_path(source), disassembly: source.module().is_some() };
        }
        FrameCode::Missing
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            FrameCode::File(path) | FrameCode::Served { path, .. } => Some(path),
            FrameCode::Missing => None,
        }
    }

    pub fn is_file(&self) -> bool {
        matches!(self, FrameCode::File(_))
    }

    pub fn is_disassembly(&self) -> bool {
        matches!(self, FrameCode::Served { disassembly: true, .. })
    }
}

/// A running session and what is read of it.
pub struct Live {
    /// Every session of this run (js-debug adds a child per process), by id;
    /// the first is the one dove started.
    sessions: Vec<(u64, Arc<Session>)>,
    /// The session whose threads are shown.
    active: u64,
    pub config: LaunchConfig,
    pub status: Status,
    pub threads: Vec<ThreadRow>,
    pub thread: Option<i64>,
    pub frames: Vec<StackFrame>,
    /// Where each of `frames` shows its code (same order).
    pub code: Vec<FrameCode>,
    /// How many frames the thread has in all, when more than were read.
    pub total_frames: Option<u32>,
    pub frame: usize,
    /// The frame picked when the program stopped (where it is looked at:
    /// the first of the project's frames on a panic); `frame` moves off
    /// it when another is picked in the call stack.
    pub stop_frame: usize,
    pub scopes: Vec<Scope>,
    pub children: HashMap<i64, Children>,
    pub watches: Vec<WatchValue>,
    /// "Stop when it changes": the values watched for changes, in the
    /// order they were asked for. They live as long as the session.
    pub watchpoints: Vec<Watchpoint>,
    /// Counts stops and resumes: an answer for an older one is dropped.
    epoch: u64,
}

/// A value the program stops at when it changes (a DAP data breakpoint).
#[derive(Clone, Debug, PartialEq)]
pub struct Watchpoint {
    /// What the user picked ("edits.pending").
    pub name: SharedString,
    /// The adapter's id for the value.
    pub data_id: String,
    /// The adapter's description of it ("edits.pending (4 bytes)").
    pub description: SharedString,
    /// Whether the adapter could set it (`None` until it answers).
    pub verified: Option<bool>,
}

impl Live {
    pub fn session(&self) -> Option<&Arc<Session>> {
        self.sessions.iter().find(|(id, _)| *id == self.active).or_else(|| self.sessions.first()).map(|(_, session)| session)
    }

    pub fn adapter(&self) -> AdapterId {
        self.config.adapter
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
    }

    /// The panic's message while the program is paused on a panic.
    pub fn panic(&self) -> Option<SharedString> {
        match &self.status {
            Status::Paused { reason, text } if reason.as_ref() == "panic" => Some(text.clone().unwrap_or_else(|| "a panic".into())),
            _ => None,
        }
    }

    pub fn selected_frame(&self) -> Option<&StackFrame> {
        self.frames.get(self.frame)
    }

    /// Where the selected frame's code shows.
    pub fn selected_code(&self) -> &FrameCode {
        self.code.get(self.frame).unwrap_or(&FrameCode::Missing)
    }

    /// Whether the selected frame is Rust code, whose values read as Rust.
    pub fn is_rust(&self) -> bool {
        matches!(self.selected_code(), FrameCode::File(path) if path.extension().is_some_and(|ext| ext == "rs"))
    }

    /// A variable's value and type as shown: in Rust code, Rust's way
    /// (`150ms`, `EditStream { pending: 3 }`, `u32`) from its children.
    pub fn shown(&self, variable: &dove_dap::protocol::Variable) -> (String, Option<String>) {
        let type_ = variable.type_.clone().filter(|type_| !type_.is_empty());
        if !self.is_rust() {
            return (variable.value.clone(), type_);
        }
        let children = |reference: i64| match self.children.get(&reference) {
            Some(Children::Loaded(variables)) => Some(variables.as_slice()),
            _ => None,
        };
        let value = super::rust_values::summary(variable, &children).unwrap_or_else(|| variable.value.clone());
        (value, type_.map(|type_| super::rust_values::short_type(&type_)))
    }

    /// "goroutine 18", or the thread's short name, for the console.
    pub fn thread_long(&self) -> Option<SharedString> {
        let id = self.thread?;
        Some(match self.config.adapter {
            AdapterId::Delve => format!("goroutine {id}").into(),
            _ => self.thread_name(id),
        })
    }

    /// A thread's name when it is short, else "Thread N" by its place in id
    /// order (native thread ids are long system numbers).
    fn thread_name(&self, id: i64) -> SharedString {
        if let Some(row) = self.threads.iter().find(|row| row.id == id)
            && !row.name.is_empty()
            && row.name.len() <= 18
            && !row.name.ends_with(&id.to_string())
        {
            return row.name.clone();
        }
        let place = self.threads.iter().filter(|row| row.id < id).count() + 1;
        format!("Thread {place}").into()
    }
}

/// What a console line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    /// An expression the user evaluated.
    Input,
    /// Its result.
    Value(ValueKind),
    Error,
    Stdout,
    Stderr,
    /// The adapter's and dove's own messages.
    Info,
}

#[derive(Clone, Debug)]
pub struct ConsoleLine {
    pub kind: LineKind,
    pub text: SharedString,
}

/// A breakpoint as the adapter set it.
#[derive(Clone, Debug, Default)]
pub struct BreakpointStatus {
    pub id: Option<i64>,
    pub verified: bool,
    pub message: Option<SharedString>,
}

/// A row of the variables or watch tree.
#[derive(Clone, Debug)]
pub struct VarRow {
    /// Stable across stops: the names from the scope down.
    pub key: SharedString,
    pub depth: usize,
    pub name: SharedString,
    pub type_: Option<SharedString>,
    pub value: SharedString,
    /// The tooltip, when it says more than the value.
    pub tooltip: Option<SharedString>,
    pub kind: ValueKind,
    /// Non-zero when it has children.
    pub reference: i64,
    pub expanded: bool,
    pub loading: bool,
    /// A scope's header row (Locals, Registers).
    pub header: bool,
    /// For a watch row: its index in the watches.
    pub watch: Option<usize>,
    /// The reference of the scope or value it belongs to (0 for a watch's
    /// own row): where Set value writes it.
    pub parent: i64,
    /// How to read it again as an expression ("self.timer.deadline"),
    /// when the adapter says.
    pub expression: Option<SharedString>,
}

/// What the store tells the workspace beyond `cx.notify()`.
#[derive(Clone, Debug)]
pub enum DebugEvent {
    /// What the top strip and the flight bar show of the debugger changed.
    Activity,
}

pub struct DebugStore {
    root: Option<PathBuf>,
    persisted: Persisted,
    statuses: HashMap<(String, u32), BreakpointStatus>,
    phase: Phase,
    console: VecDeque<ConsoleLine>,
    /// Bumped whenever the console changes.
    console_revision: u64,
    /// Console lines pushed in all (the agent's `debug` tool reads on
    /// from a count).
    console_pushed: u64,
    /// Stops of every session: a later stop has a higher count.
    stops: u64,
    /// Program output after its last newline, with its kind.
    partial: Option<(LineKind, String)>,
    /// Bumped whenever what file panes draw changes (breakpoints, the
    /// execution line, inline values).
    revision: u64,
    /// Variables and watch rows open, by key; scope headers closed, by key.
    expanded: HashSet<SharedString>,
    collapsed_scopes: HashSet<SharedString>,
    /// The last adapter's exception filters, for the exceptions list when
    /// no session runs.
    filters: Option<(AdapterId, Vec<ExceptionBreakpointsFilter>)>,
    /// The file the debug toolbar floats over: where the program last
    /// stopped.
    toolbar_path: Option<PathBuf>,
    /// The window F5 came from: stops reveal their line there.
    window: Option<AnyWindowHandle>,
    next_session: u64,
    tasks: Vec<Task<()>>,
    pumps: Vec<Task<()>>,
    _builds: Option<Subscription>,
    _builds_changed: Option<Subscription>,
    /// F5 on a project with no run target yet: the build that configures
    /// it, then the targets read after it.
    configuring: Option<Configuring>,
    /// What the top strip and flight bar last showed (see [`super::activity`]).
    last_activity: Option<SharedString>,
    /// The agent driving the session, when one started or moved it.
    driver: Option<super::driver::Driver>,
    _activity: Option<Subscription>,
}

struct Configuring {
    /// The build in progress; `None` once it succeeded and the targets are
    /// being read.
    run: Option<u64>,
    root: PathBuf,
    active_file: Option<PathBuf>,
    /// The build runner's run generation when the targets were asked for.
    generation: u64,
}

impl EventEmitter<DebugEvent> for DebugStore {}

struct StoreGlobal(Entity<DebugStore>);

impl Global for StoreGlobal {}

/// The app's debugger (created on first use).
pub fn store(cx: &mut App) -> Entity<DebugStore> {
    if let Some(store) = cx.try_global::<StoreGlobal>() {
        return store.0.clone();
    }
    let store = cx.new(|cx| {
        let builds = build::builds(cx);
        let subscription = cx.subscribe(&builds, |this: &mut DebugStore, _, event: &build::BuildsEvent, cx| {
            let build::BuildsEvent::Finished { run, success, .. } = *event;
            this.build_finished(run, success, cx);
        });
        let builds_changed = cx.observe(&builds, |this: &mut DebugStore, _, cx| this.builds_changed(cx));
        let activity = cx.observe_self(|this: &mut DebugStore, cx| {
            let activity = super::activity_of(this);
            if activity != this.last_activity {
                this.last_activity = activity;
                cx.emit(DebugEvent::Activity);
            }
        });
        DebugStore {
            root: None,
            persisted: Persisted::default(),
            statuses: HashMap::new(),
            phase: Phase::Idle,
            console: VecDeque::new(),
            console_revision: 0,
            revision: 0,
            console_pushed: 0,
            stops: 0,
            partial: None,
            expanded: HashSet::new(),
            collapsed_scopes: HashSet::new(),
            filters: None,
            toolbar_path: None,
            window: None,
            next_session: 1,
            tasks: Vec::new(),
            pumps: Vec::new(),
            _builds: Some(subscription),
            _builds_changed: Some(builds_changed),
            configuring: None,
            last_activity: None,
            driver: None,
            _activity: Some(activity),
        }
    });
    cx.set_global(StoreGlobal(store.clone()));
    if let Some(root) = project_root(cx) {
        store.update(cx, |store, cx| store.ensure_root(&root, cx));
    }
    store
}

/// The store, when it exists (for drawing without creating it).
pub fn read(cx: &App) -> Option<&DebugStore> {
    cx.try_global::<StoreGlobal>().map(|store| store.0.read(cx))
}

/// Where the debugger's state for `root` is kept.
fn state_path(root: &Path) -> PathBuf {
    let layout = settings::layout_path(root);
    let name = layout.file_name().map(|name| name.to_owned()).unwrap_or_default();
    settings::config_dir().join("debug").join(name)
}

/// The project folder the workspace has open.
fn project_root(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf())
}

impl DebugStore {
    /// Load the breakpoints and watches of the project in `root` (again
    /// only when the folder changed).
    pub fn ensure_root(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.root.as_deref() == Some(root) {
            return;
        }
        self.root = Some(root.to_path_buf());
        self.persisted =
            std::fs::read_to_string(state_path(root)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        self.statuses.clear();
        if self.live().is_none() {
            self.filters = None;
        }
        self.revision += 1;
        cx.notify();
    }

    fn ensure_current_root(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = project_root(cx) {
            self.ensure_root(&root, cx);
        }
    }

    fn save(&self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let persisted = self.persisted.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = settings::write_json(&state_path(&root), &persisted) {
                    log::warn!("could not save the debugger's state: {err:#}");
                }
            })
            .detach();
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn live(&self) -> Option<&Live> {
        match &self.phase {
            Phase::Live(live) => Some(live),
            _ => None,
        }
    }

    fn live_mut(&mut self) -> Option<&mut Live> {
        match &mut self.phase {
            Phase::Live(live) => Some(live),
            _ => None,
        }
    }

    /// Whether F5 is building a project that had no run target yet.
    pub fn is_configuring(&self) -> bool {
        self.configuring.is_some()
    }

    /// Whether a session runs, or is on its way.
    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Preparing | Phase::Building { .. } | Phase::Starting { .. } | Phase::Live(_))
    }

    /// The agent driving the session (see [`super::driver`]).
    pub fn driver(&self) -> Option<&super::driver::Driver> {
        self.driver.as_ref()
    }

    pub fn set_driver(&mut self, driver: Option<super::driver::Driver>, cx: &mut Context<Self>) {
        if self.driver != driver {
            self.driver = driver;
            cx.notify();
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn console_revision(&self) -> u64 {
        self.console_revision
    }

    /// Console lines pushed since the store was made (the first line shown
    /// is number `console_pushed() - console().len()`).
    pub fn console_pushed(&self) -> u64 {
        self.console_pushed
    }

    /// Stops of every session so far.
    pub fn stops(&self) -> u64 {
        self.stops
    }

    pub fn console(&self) -> &VecDeque<ConsoleLine> {
        &self.console
    }

    pub fn breakpoints(&self) -> &[BreakpointSpec] {
        &self.persisted.breakpoints
    }

    pub fn toolbar_path(&self) -> Option<&Path> {
        self.toolbar_path.as_deref()
    }

    pub fn status_of(&self, spec: &BreakpointSpec) -> Option<&BreakpointStatus> {
        self.statuses.get(&(path_key(&spec.path), spec.line))
    }

    /// The breakpoints of `path` for its gutter: line, kind, enabled and
    /// whether the adapter set it (`None` with no session).
    pub fn marks(&self, path: &Path) -> Vec<(u32, BreakpointKind, bool, Option<bool>)> {
        let live = self.live().is_some();
        self.persisted
            .breakpoints_in(path)
            .into_iter()
            .map(|spec| {
                let verified = live.then(|| self.status_of(spec).is_some_and(|status| status.verified));
                (spec.line, spec.kind(), spec.enabled, verified)
            })
            .collect()
    }

    /// The execution lines in `path` (a source file, or the scratch file of
    /// a frame's disassembly), 1-based: where the program stopped (on a
    /// panic, the line of the project's code that panicked), and the
    /// picked frame's when another frame is picked in the call stack.
    pub fn pointers(&self, path: &Path) -> Vec<(u32, Pointer)> {
        let Some(live) = self.live().filter(|live| live.is_paused()) else {
            return Vec::new();
        };
        let key = path_key(path);
        let shown_here = |ix: usize| live.code.get(ix).and_then(FrameCode::path).is_some_and(|shown| path_key(shown) == key);
        let mut pointers = Vec::new();
        if let Some(stop) = live.frames.get(live.stop_frame).filter(|_| shown_here(live.stop_frame)) {
            let kind = if live.panic().is_some() { Pointer::Panic } else { Pointer::Stop };
            pointers.push((stop.line, kind));
        }
        if live.frame != live.stop_frame
            && let Some(frame) = live.selected_frame().filter(|_| shown_here(live.frame))
        {
            pointers.push((frame.line, Pointer::Picked));
        }
        pointers
    }

    /// The selected frame's line in `path` (1-based) and its variables, for
    /// the inline values, when it is in that file and they are read.
    pub fn frame_values(&self, path: &Path) -> Option<(u32, Vec<(String, String)>)> {
        let live = self.live().filter(|live| live.is_paused())?;
        let frame = live.selected_frame()?;
        let FrameCode::File(frame_path) = live.selected_code() else { return None };
        if path_key(frame_path) != path_key(path) {
            return None;
        }
        let mut values = Vec::new();
        for scope in live.scopes.iter().filter(|scope| !closed_by_default(scope)) {
            if let Some(Children::Loaded(variables)) = live.children.get(&scope.variables_reference) {
                // A value the adapter couldn't read says nothing in the code.
                values.extend(
                    variables
                        .iter()
                        .filter(|variable| !variable.name.is_empty() && !variable.value.starts_with("<error"))
                        .map(|variable| (variable.name.clone(), live.shown(variable).0)),
                );
            }
        }
        Some((frame.line, values))
    }

    /// The exception filters to list and whether each is on.
    pub fn exception_filters(&self) -> Vec<(ExceptionBreakpointsFilter, bool)> {
        let Some((adapter, filters)) = self.current_filters() else {
            return Vec::new();
        };
        let enabled = self.persisted.exception_filters.get(adapter.label());
        filters
            .into_iter()
            .filter(|filter| relevant_filter(adapter, filter))
            .map(|filter| {
                let on = match enabled {
                    Some(enabled) => enabled.contains(&filter.filter),
                    None => filter.default,
                };
                (filter, on)
            })
            .collect()
    }

    fn current_filters(&self) -> Option<(AdapterId, Vec<ExceptionBreakpointsFilter>)> {
        if let Some(live) = self.live()
            && let Some(session) = live.session()
        {
            return Some((live.adapter(), session.capabilities().exception_breakpoint_filters.clone()));
        }
        self.filters.clone()
    }

    // Breakpoints.

    /// Add a breakpoint on 1-based `line` of `path`, or remove the one there.
    pub fn toggle_breakpoint(&mut self, path: &Path, line: u32, cx: &mut Context<Self>) {
        self.ensure_current_root(cx);
        self.persisted.toggle(path, line);
        self.breakpoints_changed(path, cx);
    }

    /// Turn the breakpoint on `line` on or off (keeping it).
    pub fn set_enabled(&mut self, path: &Path, line: u32, enabled: bool, cx: &mut Context<Self>) {
        if let Some(ix) = self.persisted.find(path, line) {
            self.persisted.breakpoints[ix].enabled = enabled;
            self.breakpoints_changed(path, cx);
        }
    }

    /// Set a breakpoint's condition, hit count or log message, adding the
    /// breakpoint when there is none on `line`.
    pub fn edit_breakpoint(&mut self, path: &Path, line: u32, field: BreakpointField, value: Option<String>, cx: &mut Context<Self>) {
        self.ensure_current_root(cx);
        let ix = match self.persisted.find(path, line) {
            Some(ix) => ix,
            None => {
                self.persisted.breakpoints.push(BreakpointSpec::new(path.to_path_buf(), line));
                self.persisted.breakpoints.len() - 1
            }
        };
        field.set(&mut self.persisted.breakpoints[ix], value);
        self.persisted.breakpoints[ix].enabled = true;
        self.breakpoints_changed(path, cx);
    }

    pub fn remove_breakpoint(&mut self, path: &Path, line: u32, cx: &mut Context<Self>) {
        if let Some(ix) = self.persisted.find(path, line) {
            self.persisted.breakpoints.remove(ix);
            self.breakpoints_changed(path, cx);
        }
    }

    /// Set `spec` (its condition, hit count and log message as given),
    /// replacing the breakpoint on its line.
    pub fn put_breakpoint(&mut self, spec: BreakpointSpec, cx: &mut Context<Self>) {
        self.ensure_current_root(cx);
        let path = spec.path.clone();
        match self.persisted.find(&path, spec.line) {
            Some(ix) => self.persisted.breakpoints[ix] = spec,
            None => self.persisted.breakpoints.push(spec),
        }
        self.breakpoints_changed(&path, cx);
    }

    pub fn remove_all_breakpoints(&mut self, cx: &mut Context<Self>) {
        let files = self.persisted.files();
        self.persisted.breakpoints.clear();
        for file in files {
            self.breakpoints_changed(&file, cx);
        }
    }

    /// The file's breakpoints moved with edits (see [`Persisted::relocate`]).
    pub fn relocate(&mut self, path: &Path, lines: &[u32], cx: &mut Context<Self>) {
        if self.persisted.relocate(path, lines) {
            self.breakpoints_changed(path, cx);
        }
    }

    fn breakpoints_changed(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.revision += 1;
        self.save(cx);
        self.sync_file(path, cx);
        cx.notify();
    }

    /// The enabled breakpoints of `path`, as DAP asks for them.
    fn source_breakpoints(&self, path: &Path) -> Vec<SourceBreakpoint> {
        self.persisted
            .breakpoints_in(path)
            .into_iter()
            .filter(|spec| spec.enabled)
            .map(|spec| SourceBreakpoint {
                line: spec.line,
                column: None,
                condition: spec.condition.clone(),
                hit_condition: spec.hit_condition.clone(),
                log_message: spec.log_message.clone(),
            })
            .collect()
    }

    /// Send `path`'s breakpoints to every running session.
    fn sync_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(live) = self.live() else { return };
        let breakpoints = self.source_breakpoints(path);
        let sessions: Vec<Arc<Session>> = live.sessions.iter().map(|(_, session)| session.clone()).collect();
        let path = path.to_path_buf();
        let task = cx.spawn(async move |this, cx| {
            for session in sessions {
                let result = session.set_breakpoints(&path, &breakpoints).await;
                let path = path.clone();
                let requested = breakpoints.clone();
                if this
                    .update(cx, |this, cx| match result {
                        Ok(set) => this.apply_statuses(&path, &requested, &set, cx),
                        Err(err) => this.push_console(LineKind::Error, format!("Breakpoints in {}: {err}", path.display()), cx),
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        self.tasks.push(task);
    }

    /// Record what the adapter made of `requested` (same order).
    fn apply_statuses(
        &mut self,
        path: &Path,
        requested: &[SourceBreakpoint],
        set: &[dove_dap::protocol::Breakpoint],
        cx: &mut Context<Self>,
    ) {
        let key = path_key(path);
        self.statuses.retain(|(file, _), _| *file != key);
        for (asked, got) in requested.iter().zip(set) {
            self.statuses.insert(
                (key.clone(), asked.line),
                BreakpointStatus { id: got.id, verified: got.verified, message: got.message.clone().map(Into::into) },
            );
        }
        self.revision += 1;
        cx.notify();
    }

    // Exceptions.

    pub fn set_exception_filter(&mut self, filter: &str, on: bool, cx: &mut Context<Self>) {
        let Some((adapter, _)) = self.current_filters() else { return };
        let mut enabled: Vec<String> =
            self.exception_filters().into_iter().filter(|(_, enabled)| *enabled).map(|(filter, _)| filter.filter).collect();
        enabled.retain(|existing| existing != filter);
        if on {
            enabled.push(filter.to_owned());
        }
        self.persisted.exception_filters.insert(adapter.label().to_owned(), enabled.clone());
        self.save(cx);
        cx.notify();
        let Some(live) = self.live() else { return };
        let sessions: Vec<Arc<Session>> = live.sessions.iter().map(|(_, session)| session.clone()).collect();
        self.tasks.push(cx.spawn(async move |this, cx| {
            for session in sessions {
                if let Err(err) = session.set_exception_breakpoints(&enabled).await {
                    let _ = this.update(cx, |this, cx| this.push_console(LineKind::Error, format!("Exception breakpoints: {err}"), cx));
                }
            }
        }));
    }

    // Watches.

    pub fn add_watch(&mut self, expression: String, cx: &mut Context<Self>) {
        let expression = expression.trim().to_owned();
        if expression.is_empty() {
            return;
        }
        self.ensure_current_root(cx);
        self.persisted.watches.push(expression);
        self.save(cx);
        self.evaluate_watches(cx);
        cx.notify();
    }

    pub fn remove_watch(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.persisted.watches.len() {
            self.persisted.watches.remove(ix);
            if let Some(live) = self.live_mut()
                && ix < live.watches.len()
            {
                live.watches.remove(ix);
            }
            self.save(cx);
            cx.notify();
        }
    }

    // Starting.

    /// F5: continue when paused; else start debugging what Run runs (or
    /// the launch configuration, or the script in front).
    pub fn start_or_continue(&mut self, active_file: Option<PathBuf>, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        match &self.phase {
            Phase::Live(live) if live.is_paused() => {
                self.resume(cx);
                return;
            }
            Phase::Live(_) | Phase::Preparing | Phase::Building { .. } | Phase::Starting { .. } | Phase::Installing { .. } => {
                return;
            }
            Phase::Idle | Phase::Ended { .. } | Phase::NeedsAdapter { .. } => {}
        }
        let Some(root) = project_root(cx) else { return };
        self.ensure_root(&root, cx);
        self.window = window.or(self.window);
        // A new session: the last one's messages are history.
        self.clear_console(cx);
        self.driver = None;
        self.prepare(root, active_file, true, cx);
    }

    /// Find the launch configuration (in the background) and go on with it.
    /// When the project builds but has no run target yet (a CMake project
    /// never configured), and `may_build`, build it first (that configures
    /// it) and try again once its targets are read.
    fn prepare(&mut self, root: PathBuf, active_file: Option<PathBuf>, may_build: bool, cx: &mut Context<Self>) {
        self.phase = Phase::Preparing;
        cx.notify();
        let target = build::run_target(cx);
        let buildable = may_build && build::has_build_system(cx);
        let task = cx.spawn(async move |this, cx| {
            let file = active_file.clone();
            let found = cx
                .background_executor()
                .spawn(async move { pick_config(&root, target, file.as_deref(), buildable).map(|config| (config, root)) })
                .await;
            let _ = this.update(cx, |this, cx| match found {
                Ok((Some(config), _)) => this.resolve_adapter(config, cx),
                Ok((None, root)) => this.configure_first(root, active_file, cx),
                // Nothing to debug: the notification says so; the console
                // keeps only what sessions said.
                Err(message) => this.fail_quietly(message, cx),
            });
        });
        self.tasks.push(task);
    }

    /// Build the project (configuring it), then debug what it runs.
    fn configure_first(&mut self, root: PathBuf, active_file: Option<PathBuf>, cx: &mut Context<Self>) {
        build::start(dove_build::Job::Build, root.clone(), cx);
        let Some(run) = build::running_id(cx) else {
            self.fail_quietly("Could not start the build".to_owned(), cx);
            return;
        };
        self.push_console(LineKind::Info, "Building the project first: it has no run target yet".to_owned(), cx);
        self.configuring = Some(Configuring { run: Some(run), root, active_file, generation: build::run_generation(cx) });
        self.show_build(cx);
    }

    /// The build runner changed: once the configuring build's targets are
    /// read, start debugging.
    fn builds_changed(&mut self, cx: &mut Context<Self>) {
        // Its build will never finish: another build replaced it, or it
        // was stopped elsewhere.
        if let Phase::Building { run, config, .. } = &self.phase
            && let Some(why) = build::replaced(*run, cx)
        {
            self.phase = Phase::Ended { message: format!("{why}: {} was not started", config.name).into() };
            cx.notify();
            return;
        }
        let Some(configuring) = &self.configuring else { return };
        if configuring.run.is_some() || build::run_generation(cx) == configuring.generation {
            return;
        }
        if build::run_target(cx).is_none() {
            return;
        }
        let Some(configuring) = self.configuring.take() else { return };
        self.prepare(configuring.root, configuring.active_file, false, cx);
    }

    /// Debug a process that already runs.
    pub fn attach(&mut self, process: &ProcessInfo, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        self.launch_config(launch::attach(process), window, cx);
    }

    /// Debug `config` (a test binary with its filter, `go test` through
    /// Delve's `mode: "test"`, pytest through debugpy's `module`, a test
    /// runner under js-debug, an attach to a waiting `dotnet test` host...),
    /// stopping the session that runs. Finds its adapter (offering to
    /// install a missing one), builds first when `config.build_first`, and
    /// shows the Debug pane and console. `window`: where stops reveal their
    /// line (the active window when `None`).
    pub fn launch_config(&mut self, config: LaunchConfig, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        if self.live().is_some() {
            self.stop(cx);
        }
        self.ensure_current_root(cx);
        if self.filters.as_ref().is_some_and(|(adapter, _)| *adapter != config.adapter) {
            self.filters = None;
        }
        self.clear_console(cx);
        self.driver = None;
        self.window = window.or(self.window).or_else(|| cx.active_window());
        self.phase = Phase::Preparing;
        cx.notify();
        self.resolve_adapter(config, cx);
    }

    /// Find `config`'s adapter (in the background): start, or offer to
    /// install it.
    fn resolve_adapter(&mut self, config: LaunchConfig, cx: &mut Context<Self>) {
        self.phase = Phase::Preparing;
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let mut config = config;
                    let command = launch::find_adapter(&mut config);
                    (config, command)
                })
                .await;
            let _ = this.update(cx, |this, cx| match found {
                (config, Ok(command)) => this.build_then_launch(config, command, cx),
                (config, Err(adapter)) => {
                    let how: SharedString = install::describe(adapter).into();
                    let (console, notice) = if install::installable(adapter) {
                        (
                            format!("{} needs {}, which isn't installed. Install it: {how}", config.name, adapter.label()),
                            format!("Debugging {} needs {}: install it from the Debug pane", config.name, adapter.label()),
                        )
                    } else {
                        // netcoredbg on Windows on Arm: nothing to install.
                        (
                            format!("{} needs {}, which isn't installed: {how}", config.name, adapter.label()),
                            format!("Debugging {} needs {}: {how}", config.name, adapter.label()),
                        )
                    };
                    this.push_console(LineKind::Info, console, cx);
                    this.notify_window(NoticeLevel::Info, notice, cx);
                    this.phase = Phase::NeedsAdapter { adapter, config, how };
                    this.show_panes(cx);
                    cx.notify();
                }
            });
        });
        self.tasks.push(task);
    }

    /// The user asked to install the missing adapter.
    pub fn install_adapter(&mut self, cx: &mut Context<Self>) {
        let Phase::NeedsAdapter { adapter, config, .. } = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.phase = Phase::Installing {
            adapter,
            config: config.clone(),
            progress: install::Progress { message: format!("Installing {}…", adapter.label()), fraction: None },
            cancel: cancel.clone(),
        };
        self.push_console(LineKind::Info, format!("Installing {}: {}", adapter.label(), install::describe(adapter)), cx);
        cx.notify();
        let (progress_tx, progress_rx) = smol::channel::unbounded::<install::Progress>();
        let worker = cx.background_executor().spawn(async move {
            let mut report = |progress: install::Progress| {
                let _ = progress_tx.try_send(progress);
            };
            install::install(adapter, &mut report, &cancel).map_err(|err| format!("{err:#}"))
        });
        let task = cx.spawn(async move |this, cx| {
            let progress = async {
                while let Ok(progress) = progress_rx.recv().await {
                    if this
                        .update(cx, |this, cx| {
                            if let Phase::Installing { progress: shown, .. } = &mut this.phase {
                                *shown = progress;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            };
            let (result, ()) = futures_join(worker, progress).await;
            let _ = this.update(cx, |this, cx| {
                let Phase::Installing { config, cancel, .. } = std::mem::replace(&mut this.phase, Phase::Idle) else {
                    return;
                };
                match result {
                    Ok(command) => {
                        this.push_console(LineKind::Info, format!("Installed {}", adapter.label()), cx);
                        let mut config = config;
                        config.adapter = command.id;
                        this.build_then_launch(config, command, cx);
                    }
                    Err(_) if cancel.load(Ordering::Relaxed) => {
                        this.push_console(LineKind::Info, format!("Installing {} was cancelled", adapter.label()), cx);
                        this.phase = Phase::NeedsAdapter { adapter, how: install::describe(adapter).into(), config };
                        cx.notify();
                    }
                    Err(err) => {
                        this.phase = Phase::NeedsAdapter { adapter, how: install::describe(adapter).into(), config };
                        this.push_console(LineKind::Error, format!("Installing {} failed: {err}", adapter.label()), cx);
                        this.notify_window(NoticeLevel::Error, format!("Installing {} failed: {err}", adapter.label()), cx);
                        cx.notify();
                    }
                }
            });
        });
        self.tasks.push(task);
    }

    /// Stop the install in progress.
    pub fn cancel_install(&mut self, cx: &mut Context<Self>) {
        if let Phase::Installing { cancel, .. } = &self.phase {
            cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    /// Forget the adapter offer.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::NeedsAdapter { .. } | Phase::Ended { .. }) {
            self.phase = Phase::Idle;
            cx.notify();
        }
    }

    fn build_then_launch(&mut self, config: LaunchConfig, command: AdapterCommand, cx: &mut Context<Self>) {
        self.show_panes(cx);
        if config.build_first
            && let Some(root) = self.root.clone()
        {
            match build::build_for_run(root, cx) {
                Ok(run) => {
                    self.phase = Phase::Building { run, config, command };
                    self.show_build(cx);
                    cx.notify();
                    return;
                }
                Err(message) => {
                    self.push_console(LineKind::Info, format!("Not building first: {message}"), cx);
                }
            }
        }
        self.launch(config, command, cx);
    }

    fn build_finished(&mut self, run: u64, success: bool, cx: &mut Context<Self>) {
        if let Some(configuring) = self.configuring.as_mut()
            && configuring.run == Some(run)
        {
            if success {
                configuring.run = None;
                configuring.generation = build::run_generation(cx);
                let root = configuring.root.clone();
                build::load_targets(root, cx);
            } else {
                self.configuring = None;
                self.fail_quietly("The build failed: nothing was started".to_owned(), cx);
            }
            return;
        }
        let Phase::Building { run: waiting, .. } = &self.phase else { return };
        if *waiting != run {
            return;
        }
        let Phase::Building { config, command, .. } = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        if success {
            self.launch(config, command, cx);
        } else {
            self.phase = Phase::Ended { message: format!("The build failed: {} was not started", config.name).into() };
            cx.notify();
        }
    }

    /// The handshake's options: every file's enabled breakpoints and the
    /// exception filters last used with this adapter.
    fn start_options(&self, adapter: AdapterId) -> StartOptions {
        StartOptions {
            breakpoints: self
                .persisted
                .files()
                .into_iter()
                .map(|file| {
                    let breakpoints = self.source_breakpoints(&file);
                    (file, breakpoints)
                })
                .filter(|(_, breakpoints)| !breakpoints.is_empty())
                .collect(),
            function_breakpoints: Vec::new(),
            exception_filters: self.persisted.exception_filters.get(adapter.label()).cloned(),
        }
    }

    fn launch(&mut self, config: LaunchConfig, command: AdapterCommand, cx: &mut Context<Self>) {
        self.phase = Phase::Starting { config: config.clone() };
        self.statuses.clear();
        if self.filters.as_ref().is_some_and(|(adapter, _)| *adapter != config.adapter) {
            self.filters = None;
        }
        self.toolbar_path = None;
        self.revision += 1;
        let verb = match config.request {
            RequestKind::Launch => "Launching",
            RequestKind::Attach => "Attaching to",
        };
        let what = if config.description.is_empty() { config.name.clone() } else { config.description.clone() };
        self.push_console(LineKind::Info, format!("{verb} {what} …"), cx);
        cx.notify();
        // A Rust program under lldb-dap (which has no panic filter of its
        // own) pauses on a panic instead of ending, and loads rustc's LLDB
        // formatters so `&str` / `Vec` / structs display as values.
        let mut config = config;
        let rust_lldb = config.adapter == AdapterId::LldbDap && self.root.as_deref().is_some_and(|root| root.join("Cargo.toml").is_file());
        if rust_lldb {
            stop_on_panics(&mut config);
        }
        let options = self.start_options(config.adapter);
        let started = cx.background_executor().spawn(async move {
            if rust_lldb && let Some(etc) = rust_lldb_etc() {
                add_rust_formatters(&mut config, &etc);
            }
            let started = Session::start(&command, config, &options).await;
            (started, options)
        });
        let task = cx.spawn(async move |this, cx| {
            let (started, options) = started.await;
            let _ = this.update(cx, |this, cx| this.started(started, &options, None, cx));
        });
        self.tasks.push(task);
    }

    /// A session (or, with `parent`, a child session) finished its
    /// handshake.
    fn started(
        &mut self,
        started: Result<Started, dove_dap::client::ClientError>,
        options: &StartOptions,
        parent: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Started { session, breakpoints } = match started {
            Ok(started) => started,
            Err(err) => {
                if parent.is_none() {
                    let name = match &self.phase {
                        Phase::Starting { config } => config.name.clone(),
                        _ => String::new(),
                    };
                    self.fail(format!("Could not start debugging {name}: {err}"), cx);
                } else {
                    self.push_console(LineKind::Error, format!("A child session failed: {err}"), cx);
                }
                return;
            }
        };
        let session = Arc::new(session);
        let id = self.next_session;
        self.next_session += 1;
        for ((path, set), (_, requested)) in breakpoints.iter().zip(&options.breakpoints) {
            self.apply_statuses(path, requested, set, cx);
        }
        let filters = session.capabilities().exception_breakpoint_filters.clone();
        self.filters = Some((session.adapter(), filters));
        match (&mut self.phase, parent) {
            (Phase::Live(live), Some(_)) => {
                // js-debug's real program: show its threads from now on.
                live.sessions.push((id, session.clone()));
                live.active = id;
            }
            (_, Some(_)) => return,
            (phase, None) => {
                let Phase::Starting { config } = std::mem::replace(phase, Phase::Idle) else {
                    // Stopped while starting.
                    let session = session.clone();
                    cx.background_executor().spawn(async move { session.stop().await }).detach();
                    return;
                };
                *phase = Phase::Live(Live {
                    sessions: vec![(id, session.clone())],
                    active: id,
                    config,
                    status: Status::Running,
                    threads: Vec::new(),
                    thread: None,
                    frames: Vec::new(),
                    code: Vec::new(),
                    total_frames: None,
                    frame: 0,
                    stop_frame: 0,
                    scopes: Vec::new(),
                    children: HashMap::new(),
                    watches: Vec::new(),
                    watchpoints: Vec::new(),
                    epoch: 0,
                });
            }
        }
        let events = session.events();
        let pump = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let event = SessionEvent::from_client(event);
                let closed = matches!(event, SessionEvent::Closed(_));
                if this.update(cx, |this, cx| this.on_event(id, event, cx)).is_err() || closed {
                    break;
                }
            }
        });
        self.pumps.push(pump);
        self.refresh_threads(cx);
        cx.notify();
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.push_console(LineKind::Error, message.clone(), cx);
        self.fail_quietly(message, cx);
    }

    /// End with a notification only (nothing for the console).
    fn fail_quietly(&mut self, message: String, cx: &mut Context<Self>) {
        self.notify_window(NoticeLevel::Error, message.clone(), cx);
        self.phase = Phase::Ended { message: message.into() };
        cx.notify();
    }

    // Events.

    fn session_by_id(&self, id: u64) -> Option<Arc<Session>> {
        self.live()?.sessions.iter().find(|(session, _)| *session == id).map(|(_, session)| session.clone())
    }

    fn on_event(&mut self, id: u64, event: SessionEvent, cx: &mut Context<Self>) {
        let active = self.live().is_some_and(|live| live.active == id);
        match event {
            SessionEvent::Stopped(stopped) => {
                if let Some(live) = self.live_mut() {
                    live.active = id;
                }
                self.on_stopped(stopped, cx);
            }
            SessionEvent::Continued(continued) if active => {
                let Some(live) = self.live_mut() else { return };
                let all = continued.all_threads_continued.unwrap_or(true);
                if all || live.thread == Some(continued.thread_id) {
                    self.on_resumed(cx);
                }
            }
            SessionEvent::Thread(thread) if active => {
                let Some(live) = self.live_mut() else { return };
                if thread.reason == "exited" {
                    live.threads.retain(|row| row.id != thread.thread_id);
                } else if !live.threads.iter().any(|row| row.id == thread.thread_id) {
                    live.threads.push(ThreadRow {
                        id: thread.thread_id,
                        name: format!("Thread {}", thread.thread_id).into(),
                        paused: false,
                    });
                }
                cx.notify();
            }
            SessionEvent::Output(output) => self.on_output(output, cx),
            SessionEvent::Breakpoint(event) => {
                let breakpoint = event.breakpoint;
                let Some(bp_id) = breakpoint.id else { return };
                let found = self.statuses.iter_mut().find(|(_, status)| status.id == Some(bp_id));
                if let Some((_, status)) = found {
                    status.verified = breakpoint.verified;
                    status.message = breakpoint.message.map(Into::into);
                    self.revision += 1;
                    cx.notify();
                }
            }
            SessionEvent::Exited(exited) => {
                self.flush_output(cx);
                self.push_console(LineKind::Info, format!("The program exited with code {}", exited.exit_code), cx);
            }
            SessionEvent::Terminated(_) | SessionEvent::Closed(_) => {
                let root = self.live().is_some_and(|live| live.sessions.first().map(|(first, _)| *first) == Some(id));
                if root {
                    self.end("The debug session ended", cx);
                } else if let Some(live) = self.live_mut() {
                    live.sessions.retain(|(session, _)| *session != id);
                    if live.active == id {
                        live.active = live.sessions.last().map_or(0, |(last, _)| *last);
                    }
                    cx.notify();
                }
            }
            SessionEvent::StartDebugging { request, arguments } => {
                let Some(parent) = self.session_by_id(id) else { return };
                let _ = parent.respond(&request, true);
                let options = self.start_options(parent.adapter());
                let task = cx.spawn(async move |this, cx| {
                    let started = parent.start_child(arguments, &options).await;
                    let _ = this.update(cx, |this, cx| this.started(started, &options, Some(id), cx));
                });
                self.tasks.push(task);
            }
            SessionEvent::Request(request) => {
                // dove offers no reverse requests besides startDebugging.
                if let Some(session) = self.session_by_id(id) {
                    let _ = session.respond(&request, false);
                }
            }
            SessionEvent::Invalidated if active => self.reload_frame(cx),
            // Delve and CodeLLDB run the program with their own stdio, so its
            // output is theirs; their own startup line is not the program's.
            SessionEvent::Log(line) if !line.starts_with("DAP server listening at") && !dove_dap::adapter::is_chatter(&line) => {
                self.push_console(LineKind::Stdout, line, cx)
            }
            _ => {}
        }
    }

    fn on_output(&mut self, output: OutputEvent, cx: &mut Context<Self>) {
        let kind = match output.category.as_deref() {
            Some("telemetry") => return,
            Some("stderr") => LineKind::Stderr,
            Some("stdout") => LineKind::Stdout,
            Some("important") => LineKind::Error,
            // lldb-dap on Windows hands the program its own stdio and
            // forwards it as console output: past the adapter's chatter
            // (below) that is the program's, drawn as its output (frame
            // "Dove IDE · Run tab", the debug console).
            Some("console") | None => LineKind::Stdout,
            _ => LineKind::Info,
        };
        if self.partial.as_ref().is_some_and(|(pending, _)| *pending != kind) {
            self.flush_output(cx);
        }
        // Adapters split lines across events (lldb-dap sends a stderr
        // line's first letter alone): the end without a newline waits.
        let mut text = self.partial.take().map(|(_, text)| text).unwrap_or_default();
        text.push_str(&output.output);
        let mut rest = text.as_str();
        while let Some(end) = rest.find('\n') {
            let line = rest[..end].trim_end_matches('\r');
            // lldb-dap's banner and setup echo are about itself, not the
            // program: the console shows the program.
            if !dove_dap::adapter::is_chatter(line) {
                self.push_console(kind, line.to_owned(), cx);
            }
            rest = &rest[end + 1..];
        }
        if !rest.is_empty() {
            self.partial = Some((kind, rest.to_owned()));
        }
    }

    /// Show the output line not ended yet (the program stopped or ended).
    fn flush_output(&mut self, cx: &mut Context<Self>) {
        if let Some((kind, text)) = self.partial.take() {
            let line = text.trim_end_matches('\r');
            if !dove_dap::adapter::is_chatter(line) {
                self.push_console(kind, line.to_owned(), cx);
            }
        }
    }

    fn on_stopped(&mut self, stopped: StoppedEvent, cx: &mut Context<Self>) {
        self.flush_output(cx);
        let Some(live) = self.live_mut() else { return };
        live.epoch += 1;
        let text = stopped.text.clone().or(stopped.description.clone());
        live.status = Status::Paused { reason: stopped.reason.clone().into(), text: text.map(Into::into) };
        let thread = stopped.thread_id.or(live.thread).or_else(|| live.threads.first().map(|row| row.id));
        live.thread = thread;
        for row in &mut live.threads {
            row.paused = stopped.all_threads_stopped || Some(row.id) == thread;
        }
        live.frames.clear();
        live.code.clear();
        live.frame = 0;
        live.scopes.clear();
        live.children.clear();
        let watches = self.persisted.watches.len();
        let Some(live) = self.live_mut() else { return };
        live.watches = vec![WatchValue::Pending; watches];
        self.revision += 1;
        self.stops += 1;
        cx.notify();
        self.refresh_threads(cx);
        self.load_stack(true, cx);
    }

    fn on_resumed(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut() else { return };
        live.epoch += 1;
        live.status = Status::Running;
        for row in &mut live.threads {
            row.paused = false;
        }
        live.frames.clear();
        live.code.clear();
        live.scopes.clear();
        live.children.clear();
        self.revision += 1;
        cx.notify();
    }

    fn end(&mut self, message: &str, cx: &mut Context<Self>) {
        self.flush_output(cx);
        if let Phase::Live(live) = std::mem::replace(&mut self.phase, Phase::Idle) {
            for (_, session) in live.sessions {
                cx.background_executor().spawn(async move { session.stop().await }).detach();
            }
        }
        self.pumps.clear();
        self.statuses.clear();
        self.push_console(LineKind::Info, message.to_owned(), cx);
        self.phase = Phase::Ended { message: message.to_owned().into() };
        self.revision += 1;
        cx.notify();
    }

    // Reading the paused program.

    fn refresh_threads(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live() else { return };
        let Some(session) = live.session().cloned() else { return };
        let task = cx.spawn(async move |this, cx| {
            let Ok(threads) = session.threads().await else { return };
            let _ = this.update(cx, |this, cx| {
                let Some(live) = this.live_mut() else { return };
                let paused_all = live.threads.iter().all(|row| row.paused) && !live.threads.is_empty();
                let paused: HashSet<i64> = live.threads.iter().filter(|row| row.paused).map(|row| row.id).collect();
                let is_paused = live.is_paused();
                live.threads = threads
                    .into_iter()
                    .map(|thread| ThreadRow {
                        paused: is_paused && (paused_all || paused.contains(&thread.id) || Some(thread.id) == live.thread),
                        name: thread_label(&thread.name).into(),
                        id: thread.id,
                    })
                    .collect();
                // The stopped thread first, then by id.
                let selected = live.thread;
                live.threads.sort_by_key(|row| (Some(row.id) != selected, row.id));
                cx.notify();
            });
        });
        self.tasks.push(task);
    }

    /// Read the selected thread's stack; `reveal` opens the top frame.
    fn load_stack(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let Some(live) = self.live() else { return };
        let (Some(session), Some(thread)) = (live.session().cloned(), live.thread) else { return };
        let epoch = live.epoch;
        let task = cx.spawn(async move |this, cx| {
            let result = session.stack_trace(thread, STACK_LEVELS).await;
            let _ = this.update(cx, |this, cx| {
                // What the panic hook printed, read before the stack takes
                // the session (a stop in `rust_panic` follows it).
                let printed = panic_message(this.console.iter().rev().take(PANIC_LOOKBACK).map(|line| line.text.as_ref()));
                let printed_place = this
                    .console
                    .iter()
                    .rev()
                    .take(PANIC_LOOKBACK)
                    .find_map(|line| crate::pages::run::log::panic_place(&line.text))
                    .map(|(_, place)| place);
                let root = this.root.as_deref().map(path_key);
                let Some(live) = this.live_mut().filter(|live| live.epoch == epoch) else { return };
                match result {
                    Ok((frames, total)) => {
                        live.total_frames = total.filter(|total| *total as usize > frames.len());
                        live.code = frames.iter().map(FrameCode::of).collect();
                        // A stop in the panic hook's `rust_panic` (the
                        // function breakpoint dove sets for Rust) is a panic.
                        if let Status::Paused { reason, text } = &mut live.status
                            && frames.first().is_some_and(|frame| is_panic_frame(&frame.name))
                        {
                            *reason = "panic".into();
                            *text = Some(printed.map(Into::into).unwrap_or_else(|| "a panic".into()));
                        }
                        let panicked = matches!(&live.status, Status::Paused { reason, .. } if reason.as_ref() == "panic");
                        // The first frame with a source file is where the
                        // user looks (not inside a runtime without sources),
                        // unless a step stopped where it went. A panic shows
                        // the first frame of the project's own code, however
                        // deep the panic machinery above it is.
                        let stepped = matches!(&live.status, Status::Paused { reason, .. } if reason.as_ref() == "step");
                        let own = |code: &FrameCode| match (code, root.as_deref()) {
                            (FrameCode::File(path), Some(root)) => super::model::in_project(Path::new(root), path),
                            _ => false,
                        };
                        live.frame = if panicked {
                            printed_place
                                .as_ref()
                                .and_then(|place| {
                                    printed_frame(live.code.iter().map(FrameCode::path).zip(frames.iter().map(|frame| frame.line)), place)
                                })
                                .or_else(|| live.code.iter().position(own))
                                .or_else(|| live.code.iter().position(FrameCode::is_file))
                                .unwrap_or(0)
                        } else {
                            live.code.iter().position(FrameCode::is_file).filter(|ix| *ix < 3 && !stepped).unwrap_or(0)
                        };
                        live.stop_frame = live.frame;
                        live.frames = frames;
                        // "Breakpoint hit · gutter.rs:47 · thread 'main'" in the console.
                        let stop = (reveal && !stepped)
                            .then(|| stop_line(&live.status, live.frames.get(live.frame), live.thread_long().as_deref()))
                            .flatten();
                        this.frame_selected(reveal, cx);
                        if let Some(stop) = stop {
                            this.push_console(LineKind::Info, stop, cx);
                        }
                    }
                    Err(err) => this.push_console(LineKind::Error, format!("Reading the stack: {err}"), cx),
                }
            });
        });
        self.tasks.push(task);
    }

    /// Pick the thread whose stack the pane shows.
    pub fn select_thread(&mut self, thread: i64, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut() else { return };
        if live.thread == Some(thread) {
            return;
        }
        live.thread = Some(thread);
        live.epoch += 1;
        live.frames.clear();
        live.code.clear();
        live.scopes.clear();
        live.children.clear();
        let paused = live.is_paused();
        self.revision += 1;
        cx.notify();
        if paused {
            self.load_stack(true, cx);
        }
    }

    /// Pick the frame whose variables the pane shows (and open its line).
    pub fn select_frame(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut() else { return };
        if ix >= live.frames.len() {
            return;
        }
        live.frame = ix;
        live.epoch += 1;
        live.scopes.clear();
        live.children.clear();
        self.frame_selected(true, cx);
    }

    fn reload_frame(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut().filter(|live| live.is_paused()) else { return };
        live.epoch += 1;
        live.scopes.clear();
        live.children.clear();
        self.frame_selected(false, cx);
    }

    /// The selected frame changed: read its scopes, the variables of the
    /// open ones, the watches; open its line when `reveal`.
    fn frame_selected(&mut self, reveal: bool, cx: &mut Context<Self>) {
        self.revision += 1;
        cx.notify();
        let Some(live) = self.live() else { return };
        let Some(frame) = live.selected_frame().cloned() else { return };
        let Some(session) = live.session().cloned() else { return };
        let epoch = live.epoch;
        match live.selected_code().clone() {
            FrameCode::File(path) => {
                self.toolbar_path = Some(path.clone());
                if reveal && frame.line > 0 {
                    let line = frame.line;
                    self.with_workspace(cx, move |workspace, window, cx| {
                        // In front, the Run view shows the stop in its own editor.
                        if !crate::pages::run::reveal(workspace, &path, line, frame.column.max(1), false, window, cx) {
                            workspace.open_file_at(path, line, frame.column.max(1), window, cx)
                        }
                    });
                }
            }
            FrameCode::Served { path, .. } => {
                self.toolbar_path = Some(path.clone());
                if reveal && let Some(source) = frame.source.clone() {
                    self.reveal_served(&session, source, path, frame.line, epoch, cx);
                }
            }
            FrameCode::Missing if reveal => {
                let missing = frame.source.as_ref().and_then(|source| source.path.as_deref());
                let message = match missing {
                    Some(path) => format!("No source to show for {}: {path} is not on this computer", frame.name),
                    None => format!("No source to show for {}", frame.name),
                };
                self.push_console(LineKind::Info, message, cx);
            }
            FrameCode::Missing => {}
        }
        let task = cx.spawn(async move |this, cx| {
            let result = session.scopes(frame.id).await;
            let _ = this.update(cx, |this, cx| {
                let expanded = this.expanded.clone();
                let Some(live) = this.live_mut().filter(|live| live.epoch == epoch) else { return };
                match result {
                    Ok(scopes) => {
                        live.scopes = scopes;
                        let open: Vec<i64> =
                            live.scopes.iter().filter(|scope| !closed_by_default(scope)).map(|scope| scope.variables_reference).collect();
                        let reopened: Vec<i64> = live
                            .scopes
                            .iter()
                            .filter(|scope| closed_by_default(scope))
                            .filter(|scope| expanded.contains(&scope_key(scope)))
                            .map(|scope| scope.variables_reference)
                            .collect();
                        cx.notify();
                        for reference in open.into_iter().chain(reopened) {
                            this.load_children(reference, cx);
                        }
                    }
                    Err(err) => this.push_console(LineKind::Error, format!("Reading the scopes: {err}"), cx),
                }
            });
        });
        self.tasks.push(task);
        self.evaluate_watches(cx);
    }

    /// Show a frame's served source (lldb-dap: its function's disassembly)
    /// at `line`: read it from the adapter into `path`, its scratch file, and
    /// open that (read again when it was open with older text: the same
    /// function loads elsewhere in another run).
    fn reveal_served(&mut self, session: &Arc<Session>, source: Source, path: PathBuf, line: u32, epoch: u64, cx: &mut Context<Self>) {
        let session = session.clone();
        let task = cx.spawn(async move |this, cx| {
            let text = match session.source(&source).await {
                Ok(text) => text,
                Err(err) => {
                    let name = source.name.clone().unwrap_or_default();
                    let _ =
                        this.update(cx, |this, cx| this.push_console(LineKind::Error, format!("Reading the code of {name}: {err}"), cx));
                    return;
                }
            };
            let write_path = path.clone();
            let written = cx
                .background_executor()
                .spawn(async move {
                    if std::fs::read_to_string(&write_path).is_ok_and(|old| old == text) {
                        return Ok(false);
                    }
                    if let Some(dir) = write_path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&write_path, text).map(|()| true)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.live().is_none_or(|live| live.epoch != epoch) {
                    return;
                }
                let changed = match written {
                    Ok(changed) => changed,
                    Err(err) => {
                        this.push_console(LineKind::Error, format!("Writing {}: {err}", path.display()), cx);
                        return;
                    }
                };
                this.with_workspace(cx, move |workspace, window, cx| {
                    if crate::pages::run::reveal(workspace, &path, line, 1, changed, window, cx) {
                        return;
                    }
                    if changed && let Some(file) = workspace.open_file_panel(&path, cx) {
                        file.update(cx, |file, cx| file.reload(window, cx));
                    }
                    workspace.open_file_at(path, line, 1, window, cx)
                });
            });
        });
        self.tasks.push(task);
    }

    /// Read a variables reference's children (once per stop).
    fn load_children(&mut self, reference: i64, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut() else { return };
        if reference <= 0 || live.children.contains_key(&reference) {
            return;
        }
        live.children.insert(reference, Children::Loading);
        let Some(session) = live.session().cloned() else { return };
        let epoch = live.epoch;
        let task = cx.spawn(async move |this, cx| {
            let result = session.variables(reference).await;
            let _ = this.update(cx, |this, cx| {
                let Some(live) = this.live_mut().filter(|live| live.epoch == epoch) else { return };
                let loaded = match result {
                    Ok(variables) => Children::Loaded(variables),
                    Err(err) => Children::Failed(err.to_string().into()),
                };
                live.children.insert(reference, loaded);
                this.revision += 1;
                cx.notify();
                // Children the user had open last time open again.
                this.reopen_expanded(cx);
                this.read_for_summaries(reference, cx);
            });
        });
        self.tasks.push(task);
    }

    /// In Rust code, read the children a summary is made of (a struct's
    /// fields, a `Duration`'s) for the frame's variables and their fields,
    /// once `reference`'s are read.
    fn read_for_summaries(&mut self, reference: i64, cx: &mut Context<Self>) {
        let Some(live) = self.live().filter(|live| live.is_rust()) else { return };
        let loaded = |reference: i64| match live.children.get(&reference) {
            Some(Children::Loaded(variables)) => Some(variables.as_slice()),
            _ => None,
        };
        let scope = |reference: i64| live.scopes.iter().any(|scope| scope.variables_reference == reference);
        let near = scope(reference)
            || live
                .scopes
                .iter()
                .filter_map(|scope| loaded(scope.variables_reference))
                .flatten()
                .any(|variable| variable.variables_reference == reference);
        if !near {
            return;
        }
        let wanted: Vec<i64> = loaded(reference)
            .into_iter()
            .flatten()
            .filter(|variable| super::rust_values::needs_children(variable))
            .map(|variable| variable.variables_reference)
            .collect();
        for reference in wanted {
            self.load_children(reference, cx);
        }
    }

    /// Load the children of every open row whose own children are not read.
    fn reopen_expanded(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<i64> = self
            .variable_rows()
            .into_iter()
            .chain(self.watch_rows())
            .filter(|row| row.expanded && row.reference > 0)
            .filter(|row| self.live().is_some_and(|live| !live.children.contains_key(&row.reference)))
            .map(|row| row.reference)
            .collect();
        for reference in wanted {
            self.load_children(reference, cx);
        }
    }

    /// Why "Stop when it changes" can't be used now ("Pause first"), or
    /// `None` when it can: it needs a paused session whose adapter has
    /// data breakpoints. Short, for the menu row's detail.
    pub fn watch_changes_unavailable(&self) -> Option<SharedString> {
        let Some(session) = self.live().and_then(Live::session) else { return Some("Debug first".into()) };
        if !session.supports_data_breakpoints() {
            return Some(format!("Not in {}", session.adapter().label()).into());
        }
        if !self.live().is_some_and(Live::is_paused) {
            return Some("Pause first".into());
        }
        None
    }

    /// "Stop when it changes": watch `row`'s value with a data breakpoint;
    /// the program stops ("Value changed") when it is written.
    pub fn stop_when_changes(&mut self, row: &VarRow, cx: &mut Context<Self>) {
        if row.header || self.watch_changes_unavailable().is_some() {
            return;
        }
        let Some(live) = self.live() else { return };
        let Some(session) = live.session().cloned() else { return };
        let frame = live.selected_frame().map(|frame| frame.id);
        // A watch's own row is an expression in the frame; any other row is
        // a child of its parent's reference.
        let (reference, name) = match (row.watch, row.depth) {
            (Some(_), 0) => (0, row.expression.clone().unwrap_or_else(|| row.name.clone()).to_string()),
            _ => (row.parent, row.name.to_string()),
        };
        let shown: SharedString = row.expression.clone().unwrap_or_else(|| row.name.clone());
        let task = cx.spawn(async move |this, cx| {
            let info = session.data_breakpoint_info(reference, &name, frame).await;
            let _ = this.update(cx, |this, cx| {
                let info = match info {
                    Ok(info) => info,
                    Err(err) => {
                        this.push_console(LineKind::Error, format!("Watching {shown}: {err}"), cx);
                        return;
                    }
                };
                let Some(data_id) = info.data_id.filter(|id| !id.is_empty()) else {
                    let why = if info.description.is_empty() { "the debugger can't watch it".to_owned() } else { info.description };
                    this.push_console(LineKind::Error, format!("Can't stop when {shown} changes: {why}"), cx);
                    return;
                };
                let Some(live) = this.live_mut() else { return };
                if live.watchpoints.iter().any(|watchpoint| watchpoint.data_id == data_id) {
                    return;
                }
                live.watchpoints.push(Watchpoint { name: shown.clone(), data_id, description: info.description.into(), verified: None });
                this.send_watchpoints(cx);
            });
        });
        self.tasks.push(task);
    }

    /// Stop watching watchpoint `ix`.
    pub fn remove_watchpoint(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(live) = self.live_mut() else { return };
        if ix < live.watchpoints.len() {
            live.watchpoints.remove(ix);
            self.send_watchpoints(cx);
        }
    }

    /// Send the watchpoints to the adapter and keep what it says of each.
    fn send_watchpoints(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        cx.notify();
        let Some(live) = self.live() else { return };
        let Some(session) = live.session().cloned() else { return };
        let breakpoints: Vec<DataBreakpoint> = live
            .watchpoints
            .iter()
            .map(|watchpoint| DataBreakpoint {
                data_id: watchpoint.data_id.clone(),
                access_type: Some("write".to_owned()),
                ..Default::default()
            })
            .collect();
        let ids: Vec<String> = breakpoints.iter().map(|breakpoint| breakpoint.data_id.clone()).collect();
        let task = cx.spawn(async move |this, cx| {
            let result = session.set_data_breakpoints(&breakpoints).await;
            let _ = this.update(cx, |this, cx| {
                let Some(live) = this.live_mut() else { return };
                match result {
                    Ok(set) => {
                        let mut failed = Vec::new();
                        for (id, breakpoint) in ids.iter().zip(set) {
                            if let Some(watchpoint) = live.watchpoints.iter_mut().find(|watchpoint| &watchpoint.data_id == id) {
                                watchpoint.verified = Some(breakpoint.verified);
                                if !breakpoint.verified {
                                    failed.push(format!(
                                        "{}: {}",
                                        watchpoint.name,
                                        breakpoint.message.unwrap_or_else(|| "not set".to_owned())
                                    ));
                                }
                            }
                        }
                        this.revision += 1;
                        cx.notify();
                        for failure in failed {
                            this.push_console(LineKind::Error, format!("Can't stop when {failure}"), cx);
                        }
                    }
                    Err(err) => this.push_console(LineKind::Error, format!("Watching for changes: {err}"), cx),
                }
            });
        });
        self.tasks.push(task);
    }

    /// Whether the adapter can change a variable's value (Set value…).
    pub fn can_set_values(&self) -> bool {
        self.live().and_then(Live::session).is_some_and(|session| session.capabilities().supports_set_variable)
    }

    /// Set variable `row` to `value` (an expression in the program's
    /// language), then read the frame again.
    pub fn set_value(&mut self, row: &VarRow, value: String, cx: &mut Context<Self>) {
        if row.parent <= 0 || row.header {
            return;
        }
        let Some(session) = self.live().filter(|live| live.is_paused()).and_then(Live::session).cloned() else { return };
        let (reference, name) = (row.parent, row.name.to_string());
        let task = cx.spawn(async move |this, cx| {
            let result = session.set_variable(reference, &name, &value).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => this.reload_frame(cx),
                Err(err) => this.push_console(LineKind::Error, format!("Setting {name}: {err}"), cx),
            });
        });
        self.tasks.push(task);
    }

    /// Open or close a variables, watch or scope row.
    pub fn toggle_row(&mut self, row: &VarRow, cx: &mut Context<Self>) {
        if row.header {
            if !self.collapsed_scopes.remove(&row.key) {
                self.collapsed_scopes.insert(row.key.clone());
            }
            // Expensive scopes are closed unless opened: remember those too.
            if !self.expanded.remove(&row.key) {
                self.expanded.insert(row.key.clone());
            }
        } else if !self.expanded.remove(&row.key) {
            self.expanded.insert(row.key.clone());
        }
        if !row.expanded && row.reference > 0 {
            self.load_children(row.reference, cx);
        }
        cx.notify();
    }

    fn evaluate_watches(&mut self, cx: &mut Context<Self>) {
        let watches = self.persisted.watches.clone();
        let Some(live) = self.live_mut().filter(|live| live.is_paused()) else { return };
        let Some(session) = live.session().cloned() else { return };
        live.watches = vec![WatchValue::Pending; watches.len()];
        // Watches are read in the selected frame, once the stack is read.
        let Some(frame) = live.selected_frame().map(|frame| frame.id) else { return };
        // A frame shown as its disassembly (or not at all) has no symbols
        // to resolve names with.
        let has_source = !matches!(live.selected_code(), FrameCode::Missing) && !live.selected_code().is_disassembly();
        let epoch = live.epoch;
        let task = cx.spawn(async move |this, cx| {
            for (ix, expression) in watches.into_iter().enumerate() {
                let result = session.evaluate(&expression, Some(frame), "watch").await;
                let stale = this
                    .update(cx, |this, cx| {
                        let Some(live) = this.live_mut().filter(|live| live.epoch == epoch) else { return true };
                        if let Some(slot) = live.watches.get_mut(ix) {
                            *slot = match result {
                                Ok(value) => WatchValue::Value(value),
                                Err(err) if has_source => WatchValue::Error(err.to_string().into()),
                                Err(err) => WatchValue::Unavailable(err.to_string().into()),
                            };
                        }
                        cx.notify();
                        false
                    })
                    .unwrap_or(true);
                if stale {
                    return;
                }
            }
        });
        self.tasks.push(task);
    }

    /// The variables tree as rows: the selected frame's scopes (a lone
    /// scope's variables at the top level), and the open rows' children.
    pub fn variable_rows(&self) -> Vec<VarRow> {
        self.rows_of_scopes(true)
    }

    /// The frame's own variables only, without the Globals and Registers
    /// scopes: the Run view's VARIABLES lists those, as the design does.
    pub fn local_rows(&self) -> Vec<VarRow> {
        self.rows_of_scopes(false)
    }

    fn rows_of_scopes(&self, others: bool) -> Vec<VarRow> {
        let Some(live) = self.live().filter(|live| live.is_paused()) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        // The frame's own variables (one scope open by default: Locals) at
        // the top level, as the design lists them; the other scopes
        // (Globals, Registers) follow as headers, closed until opened.
        let open_scopes = live.scopes.iter().filter(|scope| !closed_by_default(scope)).count();
        let flat = open_scopes == 1;
        if flat && let Some(scope) = live.scopes.iter().find(|scope| !closed_by_default(scope)) {
            self.push_children(live, scope.variables_reference, &scope_key(scope), 0, None, &mut rows);
        }
        for scope in &live.scopes {
            let key = scope_key(scope);
            let default_open = !closed_by_default(scope);
            if (flat && default_open) || (!others && !default_open) {
                continue;
            }
            let open = if default_open { !self.collapsed_scopes.contains(&key) } else { self.expanded.contains(&key) };
            rows.push(VarRow {
                key: key.clone(),
                depth: 0,
                name: scope.name.clone().into(),
                type_: None,
                value: SharedString::default(),
                tooltip: None,
                kind: ValueKind::Other,
                reference: scope.variables_reference,
                expanded: open,
                loading: matches!(live.children.get(&scope.variables_reference), Some(Children::Loading)),
                header: true,
                watch: None,
                parent: 0,
                expression: None,
            });
            if open {
                self.push_children(live, scope.variables_reference, &key, 1, None, &mut rows);
            }
        }
        rows
    }

    /// Whether the selected frame's scopes are read and hold none of its
    /// own variables (a system library's code has Globals and Registers at
    /// most), for the pane to say so.
    pub fn no_locals(&self) -> bool {
        let Some(live) = self.live().filter(|live| live.is_paused()) else {
            return false;
        };
        !live.scopes.is_empty()
            && live.scopes.iter().filter(|scope| !closed_by_default(scope)).all(|scope| {
                match live.children.get(&scope.variables_reference) {
                    Some(Children::Loaded(variables)) => variables.is_empty(),
                    Some(Children::Loading | Children::Failed(_)) => false,
                    None => scope.variables_reference <= 0,
                }
            })
    }

    /// The watch expressions as rows, with their values and open children.
    pub fn watch_rows(&self) -> Vec<VarRow> {
        let live = self.live().filter(|live| live.is_paused());
        let mut rows = Vec::new();
        for (ix, expression) in self.persisted.watches.iter().enumerate() {
            let key: SharedString = format!("watch:{ix}:{expression}").into();
            let value = live.and_then(|live| live.watches.get(ix));
            let (text, tooltip, type_, reference, kind) = match value {
                Some(WatchValue::Value(value)) => (
                    SharedString::from(value.result.clone()),
                    None,
                    value.type_.clone().map(SharedString::from),
                    value.variables_reference,
                    value_kind(&value.result),
                ),
                Some(WatchValue::Error(err)) => (err.clone(), None, None, 0, ValueKind::Other),
                Some(WatchValue::Unavailable(reason)) => {
                    (SharedString::new_static("not available in this frame"), Some(reason.clone()), None, 0, ValueKind::Other)
                }
                Some(WatchValue::Pending) => (SharedString::new_static("…"), None, None, 0, ValueKind::Other),
                None => (SharedString::new_static("not available"), None, None, 0, ValueKind::Other),
            };
            let expanded = reference > 0 && self.expanded.contains(&key);
            rows.push(VarRow {
                key: key.clone(),
                depth: 0,
                name: expression.clone().into(),
                type_,
                value: text,
                tooltip,
                kind,
                reference,
                expanded,
                loading: false,
                header: false,
                watch: Some(ix),
                parent: 0,
                expression: Some(expression.clone().into()),
            });
            if expanded && let Some(live) = live {
                self.push_children(live, reference, &key, 1, Some(ix), &mut rows);
            }
        }
        rows
    }

    fn push_children(&self, live: &Live, reference: i64, parent: &str, depth: usize, watch: Option<usize>, rows: &mut Vec<VarRow>) {
        let Some(Children::Loaded(variables)) = live.children.get(&reference) else {
            if let Some(Children::Failed(err)) = live.children.get(&reference) {
                rows.push(VarRow {
                    key: format!("{parent}/!").into(),
                    depth,
                    name: SharedString::new_static("error"),
                    type_: None,
                    value: err.clone(),
                    tooltip: None,
                    kind: ValueKind::Other,
                    reference: 0,
                    expanded: false,
                    loading: false,
                    header: false,
                    watch,
                    parent: reference,
                    expression: None,
                });
            }
            return;
        };
        for variable in variables {
            let key: SharedString = format!("{parent}/{}", variable.name).into();
            let (shown_value, shown_type) = live.shown(variable);
            let expanded = variable.variables_reference > 0 && self.expanded.contains(&key);
            rows.push(VarRow {
                key: key.clone(),
                depth,
                name: variable.name.clone().into(),
                type_: shown_type.map(Into::into),
                kind: value_kind(&shown_value),
                value: shown_value.into(),
                tooltip: None,
                reference: variable.variables_reference,
                expanded,
                loading: matches!(live.children.get(&variable.variables_reference), Some(Children::Loading)),
                header: false,
                watch,
                parent: reference,
                expression: variable.evaluate_name.clone().map(Into::into),
            });
            if expanded && depth < 32 {
                self.push_children(live, variable.variables_reference, &key, depth + 1, watch, rows);
            }
        }
    }

    // Stepping.

    fn with_session(
        &mut self,
        cx: &mut Context<Self>,
        run: impl AsyncFnOnce(Arc<Session>, i64) -> Result<(), dove_dap::client::ClientError> + 'static,
    ) {
        let Some(live) = self.live() else { return };
        let Some(session) = live.session().cloned() else { return };
        let thread = live.thread.or_else(|| live.threads.first().map(|row| row.id)).unwrap_or(0);
        let task = cx.spawn(async move |this, cx| {
            if let Err(err) = run(session, thread).await {
                let _ = this.update(cx, |this, cx| this.push_console(LineKind::Error, err.to_string(), cx));
            }
        });
        self.tasks.push(task);
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        if !self.live().is_some_and(Live::is_paused) {
            return;
        }
        self.with_session(cx, async |session, thread| session.resume(thread).await.map(drop));
        self.on_resumed(cx);
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        if self.live().is_some_and(|live| !live.is_paused()) {
            self.with_session(cx, async |session, thread| session.pause(thread).await);
        }
    }

    /// How far a step goes: an instruction where the thread is in code shown
    /// as its disassembly (each line an instruction), else a line.
    fn granularity(&self) -> Granularity {
        let disassembly = self.live().and_then(|live| live.code.first()).is_some_and(FrameCode::is_disassembly);
        if disassembly { Granularity::Instruction } else { Granularity::Line }
    }

    pub fn step_over(&mut self, cx: &mut Context<Self>) {
        self.step(StepKind::Over, self.granularity(), cx);
    }

    pub fn step_in(&mut self, cx: &mut Context<Self>) {
        self.step(StepKind::In, self.granularity(), cx);
    }

    pub fn step_out(&mut self, cx: &mut Context<Self>) {
        self.step(StepKind::Out, Granularity::Line, cx);
    }

    /// Step the selected thread by `granularity` (a step out leaves the
    /// function whatever it is).
    pub fn step(&mut self, kind: StepKind, granularity: Granularity, cx: &mut Context<Self>) {
        if !self.live().is_some_and(Live::is_paused) {
            return;
        }
        match kind {
            StepKind::Over => self.with_session(cx, async move |session, thread| session.step_over(thread, granularity).await),
            StepKind::In => self.with_session(cx, async move |session, thread| session.step_in(thread, granularity).await),
            StepKind::Out => self.with_session(cx, async |session, thread| session.step_out(thread).await),
        }
        self.on_resumed(cx);
    }

    /// Stop the session (or what is on its way: the build, the install).
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        match &self.phase {
            Phase::Live(_) => self.end("Stopped debugging", cx),
            Phase::Installing { .. } => self.cancel_install(cx),
            Phase::Building { .. } | Phase::Starting { .. } | Phase::Preparing => {
                let configuring = self.configuring.take().and_then(|configuring| configuring.run);
                let own = match &self.phase {
                    Phase::Building { run, .. } => Some(*run),
                    _ => configuring,
                };
                // Only its own build: another may have taken its place.
                if own.is_some() && build::running_id(cx) == own {
                    build::stop(cx);
                }
                self.phase = Phase::Ended { message: "Stopped before the program started".into() };
                self.tasks.clear();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Restart: the adapter's own restart when it has one, else stop and
    /// start the same configuration again (building first as F5 does).
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let Some(live) = self.live() else { return };
        let Some(session) = live.sessions.first().map(|(_, session)| session.clone()) else { return };
        if session.can_restart() && !live.config.build_first {
            self.push_console(LineKind::Info, "Restarting".to_owned(), cx);
            self.on_resumed(cx);
            self.with_session(cx, async move |_, _| session.restart().await);
            return;
        }
        let config = live.config.clone();
        self.end("Restarting", cx);
        self.resolve_adapter(config, cx);
    }

    // The console.

    pub fn push_console(&mut self, kind: LineKind, text: String, cx: &mut Context<Self>) {
        while self.console.len() >= MAX_CONSOLE {
            self.console.pop_front();
        }
        self.console.push_back(ConsoleLine { kind, text: text.into() });
        self.console_revision += 1;
        self.console_pushed += 1;
        cx.notify();
    }

    pub fn clear_console(&mut self, cx: &mut Context<Self>) {
        self.console.clear();
        self.console_revision += 1;
        cx.notify();
    }

    /// Evaluate `expression` in the selected frame, as the console's REPL.
    pub fn evaluate(&mut self, expression: String, cx: &mut Context<Self>) {
        let expression = expression.trim().to_owned();
        if expression.is_empty() {
            return;
        }
        self.push_console(LineKind::Input, expression.clone(), cx);
        let Some(live) = self.live() else {
            self.push_console(LineKind::Error, "Start debugging to evaluate expressions".to_owned(), cx);
            return;
        };
        let Some(session) = live.session().cloned() else { return };
        let frame = live.selected_frame().map(|frame| frame.id);
        let task = cx.spawn(async move |this, cx| {
            let result = session.evaluate(&expression, frame, "repl").await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(value) => {
                    let kind = value_kind(&value.result);
                    for line in value.result.lines() {
                        this.push_console(LineKind::Value(kind), line.to_owned(), cx);
                    }
                    // The value may have changed state (a call, an assignment).
                    this.reload_frame(cx);
                }
                Err(err) => this.push_console(LineKind::Error, err.to_string(), cx),
            });
        });
        self.tasks.push(task);
    }

    // Workspace.

    /// Run `f` on the workspace, in the window debugging started from.
    fn with_workspace(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) {
        let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else {
            return;
        };
        let Some(window) = self.window.or_else(|| cx.active_window()).or_else(|| cx.windows().first().copied()) else {
            return;
        };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
            });
        });
    }

    fn notify_window(&self, level: NoticeLevel, text: String, cx: &mut Context<Self>) {
        let Some(window) = self.window.or_else(|| cx.active_window()) else { return };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| notify(window, cx, level, text));
        });
    }

    /// The Debug pane and the debug console, docked; not while the Run
    /// view is in front, which is the debugger itself.
    fn show_panes(&self, cx: &mut Context<Self>) {
        self.with_workspace(cx, |workspace, window, cx| {
            if workspace.shown_view() != crate::views::ViewKind::Run {
                super::show_panes(workspace, window, cx);
            }
        });
    }

    /// The build's output in the code view's bottom dock; the Run view, in
    /// front, shows it itself.
    fn show_build(&self, cx: &mut Context<Self>) {
        self.with_workspace(cx, |workspace, window, cx| {
            if workspace.shown_view() != crate::views::ViewKind::Run {
                workspace.show_build_block(window, cx);
            }
        });
    }
}

/// What a stop says in the console: "Breakpoint hit · gutter.rs:47 ·
/// thread 'main'", "Paused · gutter.rs:47 · thread 'main'". `None` for a
/// step (the editor shows where it went) or a stop without a frame.
fn stop_line(status: &Status, frame: Option<&StackFrame>, thread: Option<&str>) -> Option<String> {
    let Status::Paused { reason, text } = status else { return None };
    let place = frame.and_then(|frame| {
        let path = frame.source.as_ref()?.path.as_deref()?;
        let name = path.rsplit(['/', '\\']).next()?;
        Some(format!("{name}:{}", frame.line))
    });
    let what = match reason.as_ref() {
        "step" | "goto" => return None,
        "breakpoint" | "function breakpoint" | "instruction breakpoint" => "Breakpoint hit".to_owned(),
        "data breakpoint" | "watchpoint" => "Value changed".to_owned(),
        "exception" | "panic" => match text {
            Some(text) => format!("Stopped on {text}"),
            None => "Stopped on an error".to_owned(),
        },
        "entry" => "Stopped at the start".to_owned(),
        _ => "Paused".to_owned(),
    };
    let mut line = what;
    if let Some(place) = place {
        line.push_str(&format!(" · {place}"));
    }
    if let Some(thread) = thread {
        line.push_str(&format!(" · thread '{thread}'"));
    }
    Some(line)
}

/// Whether a console line is a stop's (see [`stop_line`]), which the
/// console shows in the paused yellow.
pub fn is_stop_line(text: &str) -> bool {
    ["Breakpoint hit", "Value changed", "Stopped on ", "Stopped at the start", "Paused · "].iter().any(|start| text.starts_with(start))
}

/// Have lldb stop where the panic hook calls `rust_panic` (after it
/// printed the message), so a panic pauses where it happened. Set as an
/// lldb command before the program starts, at the function's first
/// instruction: lldb's usual spot past the prologue lands, in the PDB's
/// line table, inside an inlined abort that a panic never reaches. The
/// `?` keeps lldb-dap from echoing it into the console unless it fails.
fn stop_on_panics(config: &mut LaunchConfig) {
    let command = serde_json::Value::from(format!("?breakpoint set --name {PANIC_FUNCTION} --skip-prologue false"));
    let commands = match config.extra.remove("preRunCommands") {
        Some(serde_json::Value::Array(mut own)) => {
            own.insert(0, command);
            own
        }
        Some(own) => vec![command, own],
        None => vec![command],
    };
    config.extra.insert("preRunCommands".to_owned(), serde_json::Value::Array(commands));
}

/// Rust's `lib/rustlib/etc` directory (holding `lldb_lookup.py` and
/// `lldb_commands`) from the active `rustc` sysroot, if installed.
fn rust_lldb_etc() -> Option<PathBuf> {
    let rustc = dove_os::paths::find_program("rustc")?;
    let mut command = std::process::Command::new(rustc);
    command.args(["--print", "sysroot"]);
    dove_os::spawn::quiet(&mut command);
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let etc = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()).join("lib").join("rustlib").join("etc");
    (etc.join("lldb_lookup.py").is_file() && etc.join("lldb_commands").is_file()).then_some(etc)
}

/// Add `rustc`'s LLDB pretty-printers to `initCommands` so `lldb-dap` formats
/// Rust `&str`, `Vec`, and structs as values when used as a fallback.
fn add_rust_formatters(config: &mut LaunchConfig, etc: &Path) {
    let quote = |path: &Path| {
        let escaped = path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    };
    let mut added = vec![
        serde_json::Value::from(format!("?command script import {}", quote(&etc.join("lldb_lookup.py")))),
        serde_json::Value::from(format!("?command source -s 0 {}", quote(&etc.join("lldb_commands")))),
    ];
    let commands = match config.extra.remove("initCommands") {
        Some(serde_json::Value::Array(own)) => {
            added.extend(own);
            added
        }
        Some(own) => {
            added.push(own);
            added
        }
        None => added,
    };
    config.extra.insert("initCommands".to_owned(), serde_json::Value::Array(commands));
}

/// The frame at the place the panic hook printed, of `(file, line)` frames
/// top first. A `#[track_caller]` function (`unwrap`, an index, or the
/// project's own) panics in the name of its caller, and the caller's line is
/// where the user looks, not the line inside the function.
fn printed_frame<'a>(frames: impl IntoIterator<Item = (Option<&'a Path>, u32)>, place: &crate::pages::run::log::Place) -> Option<usize> {
    let wanted = path_key(&place.path);
    frames.into_iter().position(|(path, line)| line == place.line && path.is_some_and(|path| Path::new(&path_key(path)).ends_with(&wanted)))
}

/// Whether a frame (by its name) is the panic hook's `rust_panic`
/// ("std::panicking::rust_panic", "rust_panic").
fn is_panic_frame(name: &str) -> bool {
    let name = name.split('(').next().unwrap_or(name).trim();
    name == PANIC_FUNCTION || name.ends_with("::rust_panic")
}

/// The message of the last panic the Rust panic hook printed, from
/// console lines newest first: "attempt to subtract with overflow" of
///
/// ```text
/// thread 'main' panicked at src/gutter.rs:88:5:
/// attempt to subtract with overflow
/// note: run with `RUST_BACKTRACE=1` ...
/// ```
///
/// and of the older one-line form, `panicked at 'boom', src/main.rs:2:5`.
fn panic_message<'a>(newest_first: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut after: Vec<&str> = Vec::new();
    for line in newest_first {
        let line = line.trim_end();
        if let Some(at) = line.find(" panicked at ") {
            let rest = &line[at + " panicked at ".len()..];
            if let Some(quoted) = rest.strip_prefix('\'')
                && let Some(end) = quoted.rfind("', ")
            {
                return Some(quoted[..end].to_owned());
            }
            let message: Vec<&str> = after
                .iter()
                .rev()
                .take_while(|line| !line.starts_with("note: ") && !line.starts_with("stack backtrace:"))
                .copied()
                .collect();
            let message = message.join("\n").trim().to_owned();
            return (!message.is_empty()).then_some(message);
        }
        after.push(line);
    }
    None
}

/// Whether an adapter's exception filter applies to programs on this
/// platform: lldb's Objective-C and Swift filters only on Apple systems.
fn relevant_filter(adapter: AdapterId, filter: &ExceptionBreakpointsFilter) -> bool {
    if !matches!(adapter, AdapterId::LldbDap | AdapterId::CodeLldb) || cfg!(target_vendor = "apple") {
        return true;
    }
    let id = filter.filter.to_ascii_lowercase();
    let label = filter.label.to_ascii_lowercase();
    !(id.starts_with("objc") || id.starts_with("swift") || label.contains("objective-c") || label.contains("swift"))
}

/// Registers and globals stay closed until opened: they are long (a C++
/// program's globals are mostly the standard library's), and the frame's
/// own variables are what one looks for.
fn closed_by_default(scope: &Scope) -> bool {
    let hint = scope.presentation_hint.as_deref();
    let name = scope.name.to_ascii_lowercase();
    scope.expensive
        || matches!(hint, Some("registers" | "globals"))
        || matches!(name.as_str(), "registers" | "globals" | "global" | "statics" | "static")
}

fn scope_key(scope: &Scope) -> SharedString {
    format!("scope:{}", scope.name).into()
}

/// The scratch file a served source is shown from: named as lldb names
/// code without a source (``ntdll.dll`NtWaitForWorkViaWorkerFactory``, so
/// its tab says whose code it is), else by the source's name.
fn served_path(source: &Source) -> PathBuf {
    let name = match source.module() {
        Some(_) => source.path.as_deref().and_then(|path| path.rsplit(['/', '\\']).next()),
        None => source.name.as_deref(),
    };
    std::env::temp_dir().join("dove-debug-sources").join(sanitize(name.filter(|name| !name.is_empty()).unwrap_or("source")))
}

/// A file name safe to write.
fn sanitize(name: &str) -> String {
    name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '`') { c } else { '_' }).collect()
}

/// The configuration F5 debugs: the first of `.dove/launch.json` (or
/// `.vscode/launch.json`), else what Run starts, else the script in front.
/// `Ok(None)` when there is none yet but the project can be built
/// (`buildable`), which configures it. Blocking.
fn pick_config(
    root: &Path,
    target: Option<(dove_build::Project, dove_build::RunOptions, dove_build::Selection)>,
    active_file: Option<&Path>,
    buildable: bool,
) -> Result<Option<LaunchConfig>, String> {
    let file_error = match launch::load_file(root, active_file) {
        Ok(configs) => match configs.into_iter().next() {
            Some(config) => return Ok(Some(config)),
            None => None,
        },
        Err(err) => Some(err),
    };
    if let Some((project, options, selection)) = &target
        && !options.targets.is_empty()
    {
        return launch::from_target(project, options, selection).map(Some);
    }
    if let Some(config) = active_file.and_then(|file| launch::for_file(file, root)) {
        return Ok(Some(config));
    }
    if buildable && file_error.is_none() {
        return Ok(None);
    }
    Err(match file_error {
        Some(err) => err,
        None => "Nothing to debug: no .dove/launch.json, no run target, and the file in front is not a script dove can debug".to_owned(),
    })
}

/// Run two futures to completion together.
async fn futures_join<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let a = std::pin::pin!(a);
    let b = std::pin::pin!(b);
    smol::future::zip(a, b).await
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn frame(source: serde_json::Value) -> StackFrame {
        dove_dap::protocol::parse_body(&serde_json::json!({"id": 1, "name": "f", "line": 6, "source": source}))
    }

    #[test]
    fn the_panic_message_is_what_the_hook_printed_last() {
        let console = [
            "Launching target/debug/dove",
            "thread 'main' panicked at src/old.rs:1:1:",
            "an older panic",
            "thread 'main' panicked at crates/dove-git/src/gutter.rs:88:5:",
            "attempt to subtract with overflow",
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        ];
        assert_eq!(panic_message(console.iter().rev().copied()).as_deref(), Some("attempt to subtract with overflow"));
        let multi = ["thread 'w' panicked at src/a.rs:2:3:\r", "first line", "second line"];
        assert_eq!(panic_message(multi.iter().rev().copied()).as_deref(), Some("first line\nsecond line"));
        let old = ["thread 'main' panicked at 'boom, it's gone', src/main.rs:2:5"];
        assert_eq!(panic_message(old.iter().rev().copied()).as_deref(), Some("boom, it's gone"));
        assert_eq!(panic_message(["just output"].into_iter()), None);
    }

    #[test]
    fn only_the_panic_hook_frame_is_a_panic() {
        assert!(is_panic_frame("std::panicking::rust_panic"));
        assert!(is_panic_frame("rust_panic"));
        // How the MSVC toolchain's PDB names it.
        assert!(is_panic_frame("__rustc::rust_panic"));
        assert!(is_panic_frame("std::panicking::rust_panic(void*)"));
        assert!(!is_panic_frame("std::panicking::rust_panic_with_hook"));
        assert!(!is_panic_frame("dove_git::gutter::not_rust_panic_here"));
    }

    #[test]
    fn frames_show_their_file_or_the_code_the_adapter_serves() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let file = frame(serde_json::json!({"name": "Cargo.toml", "path": manifest}));
        assert_eq!(FrameCode::of(&file), FrameCode::File(manifest.clone()));
        // lldb-dap's disassembly of a system DLL's function: its scratch
        // file is named for the module and symbol.
        let ntdll = frame(serde_json::json!({
            "name": "NtWaitForWorkViaWorkerFactory",
            "path": "C:\\Windows\\System32\\ntdll.dll`NtWaitForWorkViaWorkerFactory",
            "sourceReference": 1
        }));
        let code = FrameCode::of(&ntdll);
        assert!(code.is_disassembly());
        assert_eq!(code.path().and_then(Path::file_name).and_then(|name| name.to_str()), Some("ntdll.dll`NtWaitForWorkViaWorkerFactory"));
        // A served source that is not disassembly (js-debug's eval code).
        let eval = FrameCode::of(&frame(serde_json::json!({"name": "<eval>/VM12", "sourceReference": 12})));
        assert!(!eval.is_disassembly() && !eval.is_file());
        assert_eq!(eval.path().and_then(Path::file_name).and_then(|name| name.to_str()), Some("_eval__VM12"));
        // A runtime built elsewhere, without a served copy.
        let crt = frame(serde_json::json!({"name": "crtexe.c", "path": "/home/runner/work/crt/crtexe.c"}));
        assert_eq!(FrameCode::of(&crt), FrameCode::Missing);
        assert_eq!(FrameCode::of(&StackFrame::default()), FrameCode::Missing);
    }

    #[test]
    fn a_stop_says_why_where_and_on_which_thread() {
        let paused = |reason: &str, text: Option<&str>| Status::Paused {
            reason: reason.to_owned().into(),
            text: text.map(|text| text.to_owned().into()),
        };
        let mut top = frame(serde_json::json!({"name": "gutter.rs", "path": "/code/dove/crates/dove-git/src/gutter.rs"}));
        top.line = 47;
        let line = stop_line(&paused("breakpoint", None), Some(&top), Some("main")).expect("a breakpoint says so");
        assert_eq!(line, "Breakpoint hit · gutter.rs:47 · thread 'main'");
        assert!(is_stop_line(&line));
        assert_eq!(
            stop_line(&paused("exception", Some("panic: attempt to subtract with overflow")), Some(&top), None).as_deref(),
            Some("Stopped on panic: attempt to subtract with overflow · gutter.rs:47")
        );
        assert_eq!(stop_line(&paused("pause", None), None, Some("main")).as_deref(), Some("Paused · thread 'main'"));
        // Steps don't repeat themselves in the console, and running is no stop.
        assert_eq!(stop_line(&paused("step", None), Some(&top), Some("main")), None);
        assert_eq!(stop_line(&Status::Running, Some(&top), None), None);
        assert!(!is_stop_line("The program exited with code 0"));
    }

    #[test]
    fn a_panic_in_a_track_caller_function_pauses_at_its_caller() {
        let place = crate::pages::run::log::panic_place("thread 'main' (22768) panicked at crates/dove-git/src/gutter.rs:47:17:")
            .expect("a panic line")
            .1;
        let gutter = Path::new("C:/code/dove/crates/dove-git/src/gutter.rs");
        let other = Path::new("C:/code/dove/crates/dove-git/src/xgutter.rs");
        // rust_panic, then the function that panicked (line 93), then its caller.
        let frames = [(None, 0), (Some(gutter), 93), (Some(other), 47), (Some(gutter), 47), (Some(gutter), 20)];
        assert_eq!(printed_frame(frames, &place), Some(3));
        // A place no frame is at picks none, and the first own frame is used.
        assert_eq!(printed_frame([(Some(gutter), 93)], &place), None);
    }

    #[test]
    fn rust_formatters_prepend_to_lldb_init_commands() {
        let mut config = LaunchConfig {
            name: "calc".into(),
            adapter: AdapterId::LldbDap,
            request: RequestKind::Launch,
            program: None,
            args: Vec::new(),
            cwd: None,
            env: Default::default(),
            stop_on_entry: false,
            pid: None,
            mode: None,
            description: String::new(),
            extra: Default::default(),
            build_first: false,
            lldb_vscode: false,
        };
        config.extra.insert("initCommands".into(), serde_json::json!(["settings set target.x true"]));
        add_rust_formatters(&mut config, Path::new("/rust/lib/rustlib/etc"));
        let init = config.extra["initCommands"].as_array().expect("initCommands array");
        assert_eq!(init.len(), 3);
        assert!(init[0].as_str().unwrap().contains("lldb_lookup.py"));
        assert!(init[1].as_str().unwrap().contains("lldb_commands"));
        assert_eq!(init[2], serde_json::json!("settings set target.x true"));
    }
}
