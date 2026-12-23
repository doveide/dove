//! A terminal pane (frames "Dove IDE · Code view", "Terminal · interactions"
//! and "Code tab · empty, loading and error states"): hosts a
//! [`dove_terminal::TerminalView`] running the default shell (or another
//! one), or a shell on the folder's remote host, kept by the persistence
//! daemon (see [`crate::remote::terminal`]), or showing an agent's service
//! ([`TerminalPanel::service`]).
//!
//! An agent's terminal says whose it is and that you are watching; typing
//! in it asks first, because taking it over pauses the agent until you hand
//! it back. When the agent's run ends the strip says how. A shell of yours
//! says what it is starting and, when that is slow, why; when it exits
//! badly, the code and the line that failed, with Restart and Explain.
//! Right-click copies, pastes, clears and asks AI about the output.

mod command;
pub(crate) mod prefs;
mod shells;

pub(crate) use command::CommandFeed;

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, PoisonError, mpsc},
    time::Duration,
};

use dove_agent::tools::service::{FeedEvent, FeedStatus, ServiceFeed};
use dove_agents::{Item, ToolCard};
use dove_terminal::{AfterText, StreamEvent, StreamLink, TerminalEvent, TerminalView};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Theme,
    dock::{BasePanel, Panel, PanelEvent, PanelId, PanelState},
    input,
    kbd::Kbd,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(crate) use shells::{Shell, default_command, frequent_commands, shell_for_agent, shells, shells_found, warm_up_shells};

use crate::{
    agents::{AgentSession, AgentStore},
    chrome::confirm::Confirm,
    kit::{self, Btn, MenuItem, Role},
    panes::{PaneDeps, TerminalState, home_relative, panel_state, skin::menus},
    tasks,
    theme::{Tokens, tokens, with_alpha},
};

pub const PANEL_NAME: &str = "dove.terminal";

/// The design's terminal text: JetBrains Mono 12 on 20px lines.
const FONT_SIZE: Pixels = px(12.);
const LINE_HEIGHT: f32 = 20. / 12.;
/// How long a shell may take to say anything before the pane says why it
/// might be slow.
const SLOW_START: Duration = Duration::from_secs(2);

actions!(
    terminal,
    [
        /// The selected output, into the agents panel's message.
        AddToChat,
        /// Ask AI what the selected output means.
        ExplainOutput,
        /// Clear the screen and the scrollback (the right-click menu's
        /// Clear; no key: Ctrl K is the palette's everywhere, terminals too).
        ClearTerminal,
        SelectAllOutput,
    ]
);

/// The terminal's own keys, in its key context.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
}

/// [`bind_keys`]' bindings. Add to chat is Ctrl Shift L (Cmd Shift L on
/// macOS): plain Ctrl L clears the shell's screen.
pub(crate) fn key_bindings() -> Vec<KeyBinding> {
    let context = Some(dove_terminal::KEY_CONTEXT);
    vec![KeyBinding::new(crate::actions::secondary!("shift-l"), AddToChat, context)]
}

/// Where a shell of yours is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellState {
    /// It has said nothing yet.
    Starting,
    Running,
    Exited(i32),
}

/// How an agent's run is going, for its tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunStatus {
    Running,
    /// It, or its agent, waits for you.
    Waiting,
    Finished,
    Failed,
}

/// An agent's run shown in this pane.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AgentRun {
    pub role: Role,
    pub status: RunStatus,
}

/// Who an agent's terminal belongs to.
#[derive(Clone)]
struct Owner {
    session: Entity<AgentSession>,
    role: Role,
    /// The agent by name: "Lead", or the worker's ("worker-2").
    who: SharedString,
}

impl Owner {
    /// Agent `agent` of task `session` (a Flock worker's name; `None`: the
    /// task's own, its lead).
    fn of(session: Entity<AgentSession>, agent: Option<&str>, cx: &App) -> Self {
        let (role, who) = agent_named(agent, session.read(cx).subagents());
        Self { session, role, who }
    }
}

/// The role and name a terminal's banner gives agent `agent` of a task
/// whose agents are `agents`: the lead, or the worker by its name and
/// kind.
fn agent_named(agent: Option<&str>, agents: &[dove_agents::Subagent]) -> (Role, SharedString) {
    let Some(name) = agent else { return (Role::Worker, "Lead".into()) };
    match crate::tasks::find_agent(agents, name) {
        Some(found) => (Role::of_agent(found.agent.as_deref().unwrap_or("worker")), found.name.clone().into()),
        None => (Role::Worker, name.to_owned().into()),
    }
}

/// Where the user is with an agent's terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watch {
    /// The agent has it; typing asks first.
    Watching,
    /// "Take over …'s terminal?" is open.
    Asking,
    /// The user has it. `paused`: the agent's turn was stopped for it, and
    /// is told to go on when it is handed back.
    Taken { paused: bool },
}

/// Metadata for a terminal pane running a declarative task (`tasks.jsonc`).
#[derive(Clone, Debug)]
pub(crate) struct TaskTerminalMeta {
    pub label: SharedString,
    pub reveal: dove_tasks::RevealPolicy,
    pub hide: dove_tasks::HidePolicy,
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

pub struct TerminalPanel {
    deps: PaneDeps,
    cwd: PathBuf,
    view: Result<Entity<TerminalView>, SharedString>,
    /// The daemon block behind the view, when the daemon runs.
    session: Option<u64>,
    /// The build of the daemon that owns it.
    daemon: Option<String>,
    /// The folder the block belongs to.
    group: PathBuf,
    focus_handle: FocusHandle,
    /// The agent service the pane shows.
    service: Option<ServiceFeed>,
    /// The agent command the pane shows ("Open in Terminal" under a
    /// running command in the chat).
    command: Option<CommandFeed>,
    /// Declarative task metadata (`tasks.jsonc`), when this pane runs a task.
    task: Option<TaskTerminalMeta>,
    /// Whose service it is, once found.
    owner: RefCell<Option<Owner>>,
    watch: Watch,
    /// The task's request to run a command shown after the output, by id.
    request_shown: Option<Arc<str>>,
    /// The exited shell's card is shown after the output.
    exit_shown: bool,
    /// Redraws when the owner's task changes (a request comes or goes).
    owner_watch: Option<Subscription>,
    /// A shell other than the default, chosen from +.
    shell: Option<Shell>,
    /// Deferred restore state: while `Some(size)`, the shell or daemon
    /// session has not been spawned or attached yet and hydrates on first
    /// `render`.
    pending_restore: Option<Option<(u16, u16)>>,
    /// Redraws while the shell starts, so its notice can say how long.
    _ticker: Option<Task<()>>,
    /// A daemon block's program and when it started (Unix ms), to find its
    /// shell's process.
    block: Option<(String, u64)>,
    /// Closes an agent's terminal whose run ended (Settings › Terminal ›
    /// Keep them after the task is done).
    _closing: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// The terminal style the design asks for, in the theme's colours and the
/// font Settings › Terminal chose.
fn style(cx: &App) -> dove_terminal::TerminalStyle {
    let t = tokens(cx);
    let mut style = t.terminal_style();
    style.font_family = prefs::font(&t);
    style.font_size = FONT_SIZE;
    style.line_height = LINE_HEIGHT;
    style
}

impl TerminalPanel {
    pub fn new(deps: PaneDeps, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::resume(deps, cwd, None, None, None, window, cx)
    }

    /// A dormant restored terminal tab: keeps the persisted state for the tab
    /// bar and layout dumps, and spawns or reattaches the shell only when the
    /// tab is actually rendered.
    pub(crate) fn restored(
        deps: PaneDeps,
        cwd: PathBuf,
        session: Option<u64>,
        daemon: Option<String>,
        size: Option<(u16, u16)>,
        shell: Option<Shell>,
        cx: &mut Context<Self>,
    ) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        Self {
            deps,
            cwd,
            view: Err(SharedString::default()),
            session,
            daemon,
            group,
            focus_handle: cx.focus_handle(),
            service: None,
            command: None,
            task: None,
            owner: RefCell::new(None),
            watch: Watch::Watching,
            request_shown: None,
            exit_shown: false,
            owner_watch: None,
            shell,
            pending_restore: Some(size),
            _ticker: None,
            block: None,
            _closing: None,
            _subscriptions: Vec::new(),
        }
    }

    /// Spawn or reattach a dormant restored terminal on first display.
    fn ensure_hydrated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(size) = self.pending_restore.take() else {
            return;
        };
        let was_focused = self.focus_handle.is_focused(window);
        let view = match self.shell.clone() {
            Some(shell) => TerminalView::spawn_program_with_env(
                shell.program,
                shell.args,
                self.cwd.is_dir().then(|| self.cwd.clone()),
                prefs::env(),
                style(cx),
                cx,
            )
            .map_err(|err| SharedString::from(format!("{err:#}"))),
            None => {
                let opened = crate::remote::terminal::open(
                    &self.cwd,
                    &self.group,
                    self.session,
                    self.daemon.as_deref(),
                    size,
                    style(cx),
                    window,
                    cx,
                )
                .map_err(|err| SharedString::from(format!("{err:#}")));
                if let Ok(opened) = &opened {
                    self.session = opened.session;
                    self.daemon = opened.daemon.clone();
                    self.block = opened.shell.clone();
                }
                opened.map(|opened| opened.view)
            }
        };
        self.set_view(view, cx);
        if was_focused && let Ok(view) = &self.view {
            view.focus_handle(cx).focus(window, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_dormant(&self) -> bool {
        self.pending_restore.is_some()
    }

    /// A pane for block `session` of the daemon of build `daemon` (with
    /// grid `size`) when it still runs, else for a fresh shell in `cwd`.
    pub fn resume(
        deps: PaneDeps,
        cwd: PathBuf,
        session: Option<u64>,
        daemon: Option<String>,
        size: Option<(u16, u16)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        let opened = crate::remote::terminal::open(&cwd, &group, session, daemon.as_deref(), size, style(cx), window, cx)
            .map_err(|err| SharedString::from(format!("{err:#}")));
        let (session, daemon, block) =
            opened.as_ref().ok().map(|opened| (opened.session, opened.daemon.clone(), opened.shell.clone())).unwrap_or_default();
        let view = opened.map(|opened| opened.view);
        let mut panel = Self::with_view(deps, cwd, group, view, session, daemon, cx);
        panel.block = block;
        panel
    }

    /// A pane running `shell` (one the + menu offered) in `cwd`, on a PTY
    /// of its own.
    pub(crate) fn with_shell(deps: PaneDeps, cwd: PathBuf, shell: Shell, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        let view = TerminalView::spawn_program_with_env(
            shell.program.clone(),
            shell.args.clone(),
            cwd.is_dir().then(|| cwd.clone()),
            prefs::env(),
            style(cx),
            cx,
        )
        .map_err(|err| SharedString::from(format!("{err:#}")));
        let mut panel = Self::with_view(deps, cwd, group, view, None, None, cx);
        panel.shell = Some(shell);
        panel
    }

    /// A pane running a declarative task from `tasks.jsonc` / `.dove/tasks.jsonc`
    /// with its resolved command, args, cwd, env (`DOVE_*` + task overrides),
    /// and `reveal` / `hide` lifecycle policies.
    pub(crate) fn for_task(deps: PaneDeps, cwd: PathBuf, meta: TaskTerminalMeta, cx: &mut Context<Self>) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        let view = TerminalView::spawn_program_with_env(
            meta.program.clone(),
            meta.args.clone(),
            cwd.is_dir().then(|| cwd.clone()),
            meta.env.clone(),
            style(cx),
            cx,
        )
        .map_err(|err| SharedString::from(format!("{err:#}")));
        let mut panel = Self::with_view(deps, cwd, group, view, None, None, cx);
        panel.task = Some(meta);
        panel
    }

    /// Reuse this idle task terminal pane to run a fresh invocation of `meta`.
    pub(crate) fn rerun_task(&mut self, cwd: PathBuf, meta: TaskTerminalMeta, cx: &mut Context<Self>) {
        self.cwd = cwd.clone();
        let view = TerminalView::spawn_program_with_env(
            meta.program.clone(),
            meta.args.clone(),
            cwd.is_dir().then(|| cwd.clone()),
            meta.env.clone(),
            style(cx),
            cx,
        )
        .map_err(|err| SharedString::from(format!("{err:#}")));
        self.task = Some(meta);
        self.set_view(view, cx);
        cx.notify();
    }

    /// A pane showing one command of an agent's `bash` tool: its output so
    /// far and as it comes. It reads no input: the pane is watched, and its
    /// strip stops the command.
    pub(crate) fn command(deps: PaneDeps, feed: CommandFeed, cx: &mut Context<Self>) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        let cwd = feed.cwd().to_path_buf();
        let (view, feeding) = command::view(&feed, cx);
        let mut panel = Self::with_view(deps, cwd, group, view, None, None, cx);
        panel._subscriptions.push(feeding);
        panel.command = Some(feed);
        panel
    }

    /// A pane showing an agent's service: its output so far and as it
    /// comes, and once taken over, a line typed here (Enter) goes to its
    /// stdin. The service belongs to the agent's session; closing the pane
    /// leaves it running.
    pub fn service(deps: PaneDeps, feed: ServiceFeed, cx: &mut Context<Self>) -> Self {
        let group = deps.project.read(cx).root().to_path_buf();
        let cwd = feed.cwd().to_path_buf();
        let (sender, events) = mpsc::channel();
        let (replay, feed_events) = feed.subscribe();
        let mut first = command_line(&home_relative(&cwd), feed.command(), tokens(cx).text_muted).into_bytes();
        first.extend(crlf(&replay, &mut false));
        let _ = sender.send(StreamEvent::Replay(first));
        let forward = sender.clone();
        let forwarded = std::thread::Builder::new().name("dove-service-view".into()).spawn(move || {
            let mut after_cr = replay.last() == Some(&b'\r');
            for event in feed_events {
                let event = match event {
                    FeedEvent::Output(bytes) => StreamEvent::Output(crlf(&bytes, &mut after_cr)),
                    FeedEvent::Exited(code) => StreamEvent::Exited(code.unwrap_or(-1)),
                };
                if forward.send(event).is_err() {
                    return;
                }
            }
        });
        let link = Arc::new(ServiceLink { feed: feed.clone(), echo: sender, line: Mutex::default() });
        let view = forwarded
            .map_err(anyhow::Error::from)
            .and_then(|_| {
                TerminalView::attach_stream(
                    link,
                    events.into_iter(),
                    (120, 24),
                    feed.name().to_owned().into(),
                    Some(cwd.clone()),
                    style(cx),
                    cx,
                )
            })
            .map_err(|err| SharedString::from(format!("{err:#}")));
        if let Ok(view) = &view {
            // Watched until taken over.
            view.update(cx, |view, _| view.set_read_only(true));
        }
        let mut panel = Self::with_view(deps, cwd, group, view, None, None, cx);
        panel.service = Some(feed);
        panel
    }

    fn with_view(
        deps: PaneDeps,
        cwd: PathBuf,
        group: PathBuf,
        view: Result<Entity<TerminalView>, SharedString>,
        session: Option<u64>,
        daemon: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            deps,
            cwd,
            view: Err(SharedString::default()),
            session,
            daemon,
            group,
            focus_handle: cx.focus_handle(),
            service: None,
            command: None,
            task: None,
            owner: RefCell::new(None),
            watch: Watch::Watching,
            request_shown: None,
            exit_shown: false,
            owner_watch: None,
            shell: None,
            pending_restore: None,
            _ticker: None,
            block: None,
            _closing: None,
            _subscriptions: Vec::new(),
        };
        panel.set_view(view, cx);
        panel
    }

    /// Show `view`: follow its events and the theme, and redraw while it
    /// starts.
    fn set_view(&mut self, view: Result<Entity<TerminalView>, SharedString>, cx: &mut Context<Self>) {
        let mut subscriptions = Vec::new();
        self.exit_shown = false;
        if let Ok(view) = &view {
            view.update(cx, |view, cx| {
                view.set_exit_note(false, cx);
                view.set_options(prefs::options(), cx);
            });
            subscriptions.push(cx.subscribe(view, |this, _, event: &TerminalEvent, cx| match event {
                TerminalEvent::TitleChanged => cx.notify(),
                TerminalEvent::Exited => {
                    this.mark_failures(cx);
                    if this.is_agent() {
                        this.close_later(cx);
                    } else if let Some(meta) = this.task.clone() {
                        let exit_code = this.terminal().and_then(|v| v.read(cx).exit_status()).unwrap_or(-1);
                        this.apply_task_exit_policy(meta.reveal, meta.hide, exit_code, cx);
                    }
                    cx.notify();
                }
                TerminalEvent::FirstOutput => {
                    this._ticker = None;
                    cx.notify();
                }
                TerminalEvent::InputRefused => {
                    if this.watch == Watch::Watching && this.command.is_none() && this.is_running(cx) {
                        this.watch = Watch::Asking;
                        cx.notify();
                    }
                }
                TerminalEvent::Bell => {}
            }));
            subscriptions.push(cx.observe_global::<Theme>(|this, cx| {
                let style = style(cx);
                if let Ok(view) = &this.view {
                    view.update(cx, |view, cx| view.set_style(style, cx));
                }
                this.mark_failures(cx);
            }));
            // Settings › Terminal: its font, cursor, scrollback, copying and
            // links, as soon as they change.
            subscriptions.push(cx.observe_global::<crate::settings::store::Changed>(|this, cx| {
                let (style, options) = (style(cx), prefs::options());
                if let Ok(view) = &this.view {
                    view.update(cx, |view, cx| {
                        view.set_style(style, cx);
                        view.set_options(options, cx);
                    });
                }
            }));
            self._ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(500)).await;
                    let Ok(starting) = this.update(cx, |this, cx| {
                        cx.notify();
                        this.shell_state(cx) == ShellState::Starting
                    }) else {
                        return;
                    };
                    if !starting {
                        return;
                    }
                }
            }));
        }
        self.view = view;
        self._subscriptions = subscriptions;
    }

    pub fn terminal(&self) -> Option<&Entity<TerminalView>> {
        self.view.as_ref().ok()
    }

    /// The process id of the agent service the pane shows, if it shows one.
    pub fn service_pid(&self) -> Option<u32> {
        self.service.as_ref().map(ServiceFeed::pid)
    }

    /// Whether the pane shows `feed`'s command.
    pub(crate) fn shows_command(&self, feed: &CommandFeed) -> bool {
        self.command.as_ref().is_some_and(|shown| shown.same_command(feed))
    }

    /// It shows an agent's service or command, not a shell.
    fn is_agent(&self) -> bool {
        self.service.is_some() || self.command.is_some()
    }

    /// Where the agent's service or command is.
    fn agent_status(&self, cx: &App) -> Option<FeedStatus> {
        match (&self.service, &self.command) {
            (Some(feed), _) => Some(feed.status()),
            (None, Some(command)) => Some(command.status(cx)),
            (None, None) => None,
        }
    }

    /// The agent service's name ("cargo check") or command, else "Terminal".
    pub(crate) fn service_label(&self) -> SharedString {
        match (&self.service, &self.command) {
            (Some(feed), _) => feed.name().to_string().into(),
            (None, Some(command)) => command.label(),
            (None, None) => "Terminal".into(),
        }
    }

    /// The shell's name as the + menu shows it ("Command Prompt", "zsh").
    pub fn shell_name(&self, cx: &App) -> Option<SharedString> {
        if let Some(shell) = &self.shell {
            return Some(shell.name.clone());
        }
        let stem = self.terminal()?.read(cx).shell_name();
        Some(shells::display_name(&stem).unwrap_or(stem))
    }

    /// Type `line` into the shell and run it.
    pub(crate) fn type_line(&self, line: &str, cx: &App) {
        if let Some(view) = self.terminal() {
            view.read(cx).write(format!("{line}\r").into_bytes());
        }
    }

    pub(crate) fn shell_state(&self, cx: &App) -> ShellState {
        if self.pending_restore.is_some() {
            return ShellState::Running;
        }
        match self.terminal().map(|view| view.read(cx)) {
            Some(view) => match view.exit_status() {
                Some(code) => ShellState::Exited(code),
                None if view.has_output() => ShellState::Running,
                None => ShellState::Starting,
            },
            None => ShellState::Exited(-1),
        }
    }

    pub(crate) fn is_running(&self, cx: &App) -> bool {
        match self.agent_status(cx) {
            Some(status) => matches!(status, FeedStatus::Running { .. }),
            None => !matches!(self.shell_state(cx), ShellState::Exited(_)),
        }
    }

    /// Apply a declarative task's `reveal` / `hide` exit policy when its PTY
    /// process exits with `exit_code`.
    fn apply_task_exit_policy(
        &self,
        reveal: dove_tasks::RevealPolicy,
        hide: dove_tasks::HidePolicy,
        exit_code: i32,
        cx: &mut Context<Self>,
    ) {
        let action = dove_tasks::evaluate_exit_ui(reveal, hide, exit_code);
        if !action.close_terminal && !action.show_dock && !action.focus_terminal {
            return;
        }
        let workspace = self.deps.workspace.clone();
        let id = PanelId::from(cx.entity_id());
        cx.defer(move |cx| {
            let Some(window) = crate::projects::window_of(workspace.entity_id(), cx) else { return };
            let _ = window.update(cx, |_, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    if action.close_terminal {
                        workspace.close_panel(id, window, cx);
                    } else if action.show_dock || action.focus_terminal {
                        workspace.reveal_task_terminal(id, action.focus_terminal, window, cx);
                    }
                });
            });
        });
    }

    /// An agent's run that failed shows its failing lines in red and the
    /// rest in the secondary ink ("An agent's run failed").
    fn mark_failures(&self, cx: &mut Context<Self>) {
        let (Some(status), Ok(view)) = (self.agent_status(cx), &self.view) else {
            return;
        };
        // A run the agent stopped did not fail; the view has the exit code
        // as soon as it says the run ended.
        let failed = !matches!(status, FeedStatus::Stopped { .. }) && view.read(cx).exit_status().is_some_and(|code| code != 0);
        let t = tokens(cx);
        let colors = failed.then(|| dove_terminal::FailureColors { failure: t.red, rest: t.text_secondary });
        view.update(cx, |view, cx| view.mark_failures(colors, cx));
    }

    /// The task and agent that started the command or service: the task
    /// its service was reported with, else the one whose transcript has its
    /// card.
    fn owner(&self, cx: &App) -> Option<Owner> {
        if let Some(command) = &self.command {
            return Some(Owner::of(command.session().clone(), command.agent(), cx));
        }
        let pid = self.service_pid()?;
        if let Some(owner) = self.owner.borrow().clone() {
            return Some(owner);
        }
        let sessions = AgentStore::read_global(cx).sessions();
        let task = crate::tool_watch::existing_tabs(cx).and_then(|tabs| tabs.read(cx).task_of(pid));
        let session =
            match task.and_then(|task| sessions.iter().find(|session| session.entity_id() == task)) {
                Some(session) => session,
                None => sessions.iter().find(|session| {
                    session.read(cx).items().iter().any(
                        |item| matches!(item, Item::Tool(call) if matches!(&call.card, Some(ToolCard::Service(card)) if card.pid == pid)),
                    )
                })?,
            };
        let owner = Owner::of(session.clone(), self.service.as_ref().and_then(ServiceFeed::agent), cx);
        *self.owner.borrow_mut() = Some(owner.clone());
        Some(owner)
    }

    /// The agent's run this pane shows, if it shows one.
    pub(crate) fn agent_run(&self, cx: &App) -> Option<AgentRun> {
        let status = self.agent_status(cx)?;
        let owner = self.owner(cx);
        let role = owner.as_ref().map_or(Role::Worker, |owner| owner.role);
        let status = match status {
            FeedStatus::Running { .. } => {
                let waits = self.service.as_ref().is_some_and(|feed| feed.waits().is_some())
                    || owner.is_some_and(|owner| owner.session.read(cx).needs_you());
                if waits { RunStatus::Waiting } else { RunStatus::Running }
            }
            FeedStatus::Exited { code: Some(0), .. } | FeedStatus::Stopped { .. } => RunStatus::Finished,
            FeedStatus::Exited { .. } => RunStatus::Failed,
        };
        Some(AgentRun { role, status })
    }

    /// Show the task's pending request to run a command right after the
    /// output, as the shell line it would be and who asks ("Reviewer asked
    /// to run this. Allow it in the Agents panel →", which opens it there);
    /// take it away once it is answered.
    fn sync_request(&mut self, view: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let Some(owner) = self.owner(cx) else {
            return;
        };
        if self.owner_watch.is_none() {
            self.owner_watch = Some(cx.observe(&owner.session, |_, _, cx| cx.notify()));
        }
        let session = owner.session.read(cx);
        let request = session.approvals().find_map(|approval| {
            let parts = tasks::request_parts(&approval.title, approval.detail.as_deref());
            let command = parts.command?;
            let role = parts.agent.as_deref().map_or(Role::Worker, |agent| tasks::role_of(session, agent));
            Some((approval.id.clone(), role, command))
        });
        let id = request.as_ref().map(|(id, ..)| id.clone());
        if id == self.request_shown {
            return;
        }
        self.request_shown = id;
        let after = request.map(|(approval, role, command)| {
            let session = owner.session.clone();
            // 147773: "● Reviewer wants to run cargo bench. Answer in the
            // Agents panel →", right under the output.
            let line =
                format!("{} wants to run {}. Answer in the Agents panel \u{2192}", role.label(), crate::approvals::program(&command));
            let render = move |_: &mut Window, cx: &mut App| {
                let t = tokens(cx);
                let row = (FONT_SIZE * LINE_HEIGHT).round();
                let (session, approval) = (session.clone(), approval.clone());
                div()
                    .id("dove-terminal-request")
                    .h(row)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(t.yellow)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .child(div().size(px(6.)).rounded_full().bg(t.yellow))
                    .child(line.clone())
                    // Not a selection of the output under it.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, window, cx| crate::panes::agents_panel::show_request(session.clone(), approval.clone(), window, cx))
                    .into_any_element()
            };
            AfterText { lines: 1, render: Rc::new(render) }
        });
        view.update(cx, |view, cx| view.set_after_text(after, cx));
    }

    /// A shell that exited says so right under its last output (see
    /// [`Self::render_exited`]), the output making room for the card. The
    /// card's words are read here, once: it is drawn from inside the
    /// terminal view's own render, where the view can't be read.
    fn sync_exited(&mut self, view: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let code = match self.shell_state(cx) {
            ShellState::Exited(code) if !self.is_agent() => Some(code),
            _ => None,
        };
        if code.is_some() == self.exit_shown {
            return;
        }
        self.exit_shown = code.is_some();
        let after = code.map(|code| {
            let failure = (code != 0).then(|| failed_line(&view.read(cx).last_lines(20))).flatten();
            let card = Rc::new(ExitCard { code, shell: self.shell_name(cx).unwrap_or_else(|| "The shell".into()), failure });
            let panel = cx.entity().downgrade();
            let workspace = self.deps.workspace.clone();
            let render = move |_: &mut Window, cx: &mut App| Self::render_exited(&panel, &workspace, &card, cx);
            // The card (95px at most) and its 8px gap, in 20px rows.
            AfterText { lines: 6, render: Rc::new(render) }
        });
        view.update(cx, |view, cx| view.set_after_text(after, cx));
    }

    /// The selected output, else what is on screen.
    fn output_text(&self, cx: &App) -> Option<String> {
        let view = self.terminal()?.read(cx);
        view.selection_text().or_else(|| Some(view.last_lines(60).join("\n"))).filter(|text| !text.trim().is_empty())
    }

    /// What "Add to chat" and the chat box's "+ Context › Terminal output"
    /// put in the chat: what ran ("cargo check", else the shell) and its
    /// selected output, else what is on screen.
    pub(crate) fn chat_output(&self, cx: &App) -> Option<(SharedString, String)> {
        let text = self.output_text(cx)?;
        let source = if self.is_agent() { self.service_label() } else { self.shell_name(cx).unwrap_or_else(|| "terminal".into()) };
        Some((source, text))
    }

    fn add_to_chat(&mut self, _: &AddToChat, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((source, text)) = self.chat_output(cx) {
            crate::panes::agents_panel::add_output(source, text, window, cx);
        }
    }

    fn explain(&mut self, _: &ExplainOutput, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.output_text(cx) {
            crate::panes::agents_panel::ask(format!("Explain this terminal output:\n\n```\n{text}\n```"), None, window, cx);
        }
    }

    fn clear(&mut self, _: &ClearTerminal, _: &mut Window, cx: &mut Context<Self>) {
        // A service reads its stdin: only a shell is asked to redraw.
        let redraw = !self.is_agent();
        if let Some(view) = self.terminal() {
            view.update(cx, |view, cx| view.clear(redraw, cx));
        }
    }

    fn select_all(&mut self, _: &SelectAllOutput, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.terminal() {
            view.update(cx, |view, cx| view.select_all(cx));
        }
    }

    /// Take the agent's terminal: its turn stops (it is told to go on when
    /// the terminal is handed back) and typing goes to the program.
    fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paused = match self.owner(cx) {
            Some(owner) if owner.session.read(cx).is_working() => {
                owner.session.update(cx, |session, cx| session.cancel(cx));
                true
            }
            _ => false,
        };
        self.watch = Watch::Taken { paused };
        if let Some(view) = self.terminal() {
            view.update(cx, |view, _| view.set_read_only(false));
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Give the terminal back to its agent.
    fn hand_back(&mut self, cx: &mut Context<Self>) {
        let Watch::Taken { paused } = self.watch else {
            return;
        };
        self.watch = Watch::Watching;
        if let Some(view) = self.terminal() {
            view.update(cx, |view, _| view.set_read_only(true));
        }
        if paused && let Some(owner) = self.owner(cx) {
            let name = self.service_label();
            owner.session.update(cx, |session, cx| {
                session.prompt(
                    format!("I'm done with the terminal of `{name}` and handed it back to you. Go on where you left off."),
                    Vec::new(),
                    cx,
                )
            });
        }
        cx.notify();
    }

    /// Start the shell (or declarative task) again in the same folder.
    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::remote::terminal::removed(self.session.take(), self.daemon.take(), &self.group, cx);
        let view = if let Some(meta) = &self.task {
            TerminalView::spawn_program_with_env(
                meta.program.clone(),
                meta.args.clone(),
                self.cwd.is_dir().then(|| self.cwd.clone()),
                meta.env.clone(),
                style(cx),
                cx,
            )
            .map_err(|err| SharedString::from(format!("{err:#}")))
        } else {
            match &self.shell {
                Some(shell) => TerminalView::spawn_program_with_env(
                    shell.program.clone(),
                    shell.args.clone(),
                    Some(self.cwd.clone()),
                    prefs::env(),
                    style(cx),
                    cx,
                )
                .map_err(|err| SharedString::from(format!("{err:#}"))),
                None => match crate::remote::terminal::open(&self.cwd, &self.group, None, None, None, style(cx), window, cx) {
                    Ok(opened) => {
                        self.session = opened.session;
                        self.daemon = opened.daemon;
                        self.block = opened.shell;
                        Ok(opened.view)
                    }
                    Err(err) => Err(format!("{err:#}").into()),
                },
            }
        };
        self.set_view(view, cx);
        if let Some(view) = self.terminal() {
            view.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let id = gpui_kit::component::dock::PanelId::from(cx.entity_id());
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.close_panel(id, window, cx));
        });
    }

    /// An agent's run ended: its terminal closes after the time Settings ›
    /// Terminal keeps them (never, for "Until I close them"), shown or not.
    fn close_later(&mut self, cx: &mut Context<Self>) {
        let Some(keep) = prefs::keep_agents() else { return };
        let workspace = self.deps.workspace.clone();
        let id = gpui_kit::component::dock::PanelId::from(cx.entity_id());
        self._closing = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(keep).await;
            cx.update(|cx| {
                let Some(window) = crate::projects::window_of(workspace.entity_id(), cx) else { return };
                let _ = window.update(cx, |_, window, cx| workspace.update(cx, |workspace, cx| workspace.close_panel(id, window, cx)));
            });
        }));
    }

    /// The shell behind the pane, while it runs on this PC.
    fn shell_process(&self, cx: &App) -> Option<prefs::ShellProcess> {
        match self.terminal()?.read(cx).pid() {
            Some(pid) => Some(prefs::ShellProcess::Pid(pid)),
            None => self.block.clone().map(|(program, started_ms)| prefs::ShellProcess::Block { program, started_ms }),
        }
    }

    /// Closing a shell that still runs a command asks first (Settings ›
    /// Terminal › Ask before closing a terminal that is still running);
    /// `true`: close now.
    fn ask_to_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pending_restore.is_some() || self.is_agent() || !prefs::ask_before_close() || !self.is_running(cx) {
            return true;
        }
        // A command the shell started, else a built-in keeping the shell
        // from its prompt (nothing to name then).
        let busy = self.shell_process(cx).as_ref().map_or(prefs::Busy::Unknown, prefs::running_command);
        let command = match busy {
            prefs::Busy::Command(command) => command.trim_end_matches(".exe").to_string(),
            prefs::Busy::Unknown if self.terminal().is_some_and(|view| !prefs::at_prompt(&view.read(cx).cursor_line())) => {
                "A command".to_string()
            }
            prefs::Busy::Idle | prefs::Busy::Unknown => return true,
        };
        let answer = Confirm::new("Close this terminal?")
            .detail(format!("{command} is still running in it. Closing the terminal stops it."))
            .danger("Close")
            .cancel("Cancel")
            .ask(window, cx);
        let this = cx.entity();
        let workspace = self.deps.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                if answer.await == Some(0) {
                    let _ = workspace.update_in(cx, |workspace, window, cx| workspace.remove_panel(this, window, cx));
                }
            })
            .detach();
        false
    }

    /// The strip over an agent's terminal: whose it is, and Take over (a
    /// command, which reads no input, has Stop); once taken, Hand back;
    /// once the run ends, how it ended.
    fn render_owner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let status = self.agent_status(cx)?;
        let cwd = self.service.as_ref().map(ServiceFeed::cwd).or_else(|| self.command.as_ref().map(CommandFeed::cwd))?;
        let t = tokens(cx);
        let run = self.agent_run(cx)?;
        let role = run.role;
        let who = self.owner(cx).map_or_else(|| SharedString::from(role.label()), |owner| owner.who);
        let in_worktree = !(cwd.starts_with(&self.group) && self.group.starts_with(cwd));
        let entity = cx.entity();
        let (tint, title, detail, button): (Hsla, String, String, AnyElement) = match (status, self.watch) {
            (FeedStatus::Running { .. }, Watch::Taken { .. }) => (
                with_alpha(t.blue, 0x1a),
                format!("You have {who}'s terminal"),
                format!("{who} is paused until you hand it back"),
                Btn::new("dove-terminal-hand-back", "Hand back")
                    .small()
                    .on_click(move |_, _, cx| entity.update(cx, |this, cx| this.hand_back(cx)))
                    .into_any_element(),
            ),
            (FeedStatus::Running { .. }, _) => (
                with_alpha(role.color(&t), 0x14),
                format!("{who}'s terminal"),
                format!("you're watching \u{b7} it runs in {}", if in_worktree { "the task's worktree" } else { "the project folder" }),
                match &self.command {
                    Some(command) => {
                        let command = command.clone();
                        Btn::new("dove-terminal-stop-command", "Stop")
                            .small()
                            .tooltip("Stop this command; the agent goes on")
                            .on_click(move |_, _, cx| command.stop(cx))
                            .into_any_element()
                    }
                    None => Btn::new("dove-terminal-take-over", "Take over")
                        .small()
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.watch = Watch::Asking;
                                cx.notify();
                            })
                        })
                        .into_any_element(),
                },
            ),
            (FeedStatus::Exited { code: Some(0), after }, _) => (
                with_alpha(t.green, 0x14),
                format!("{who}'s run finished"),
                format!("exit 0 \u{b7} {} \u{b7} nothing left running", seconds(after)),
                Btn::new("dove-terminal-close", "Close tab")
                    .small()
                    .on_click(move |_, window, cx| entity.update(cx, |this, cx| this.close(window, cx)))
                    .into_any_element(),
            ),
            (FeedStatus::Stopped { after }, _) => (
                t.surface_subtle,
                format!("{who}'s run stopped"),
                format!("stopped after {} \u{b7} nothing left running", seconds(after)),
                Btn::new("dove-terminal-close", "Close tab")
                    .small()
                    .on_click(move |_, window, cx| entity.update(cx, |this, cx| this.close(window, cx)))
                    .into_any_element(),
            ),
            (FeedStatus::Exited { code, after }, _) => {
                let lines = self.terminal().map(|view| view.read(cx).last_lines(40)).unwrap_or_default();
                let tests = failed_tests(&lines);
                let code = code.map_or_else(|| "no exit code".to_string(), |code| format!("exit {code}"));
                let detail = match tests {
                    Some((failed, total)) => format!("{failed} of {total} tests \u{b7} {code}"),
                    None => format!("{code} \u{b7} {}", seconds(after)),
                };
                (
                    with_alpha(t.red, 0x14),
                    format!("{who}'s run failed"),
                    detail,
                    // The strip's buttons are small outlines; this one
                    // speaks in the AI's colour.
                    div()
                        .id("dove-terminal-explain")
                        .flex_none()
                        .px(px(9.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(t.border_strong)
                        .text_size(px(11.5))
                        .text_color(t.purple)
                        .cursor_pointer()
                        .hover(|button| button.bg(t.surface_hover))
                        .child("Explain")
                        .on_click(move |_, window, cx| entity.update(cx, |this, cx| this.explain(&ExplainOutput, window, cx)))
                        .into_any_element(),
                )
            }
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .mx(px(16.))
                .mt(px(10.))
                .pl(px(10.))
                .pr(px(8.))
                .py(px(6.))
                .rounded(px(7.))
                .bg(tint)
                .text_size(px(12.))
                .whitespace_nowrap()
                .child(kit::role_icon(role, if role == Role::Reviewer { 15. } else { 13. }, &t))
                .child(div().font_weight(FontWeight::MEDIUM).text_color(t.text).child(title))
                .child(div().min_w_0().overflow_hidden().text_ellipsis().text_color(t.text_muted).child(detail))
                .child(div().flex_1())
                .child(button)
                .into_any_element(),
        )
    }

    /// "Take over …'s terminal?", hung above the strip over the panel's
    /// tabs (drawn deferred so the panel's clip doesn't cut it).
    fn render_confirm(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.watch != Watch::Asking {
            return None;
        }
        let t = tokens(cx);
        let role = self.agent_run(cx).map_or(Role::Worker, |run| run.role);
        let who = self.owner(cx).map_or_else(|| SharedString::from(role.label()), |owner| owner.who);
        let cancel = cx.entity();
        let take = cx.entity();
        let popover = kit::popover(&t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(11.))
                    .pb(px(10.))
                    .px(px(12.))
                    .child(
                        div().flex().items_center().gap(px(7.)).child(kit::role_icon(role, 13., &t)).child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("Take over {who}'s terminal?")),
                        ),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text_secondary)
                            .child(format!("{who} pauses its current step until you hand the terminal back.")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .pt(px(6.))
                    .pb(px(10.))
                    .px(px(12.))
                    .child(Btn::new("dove-take-over-cancel", "Cancel").on_click(move |_, _, cx| {
                        cancel.update(cx, |this, cx| {
                            this.watch = Watch::Watching;
                            cx.notify();
                        })
                    }))
                    .child(
                        Btn::new("dove-take-over-confirm", "Take over")
                            .primary()
                            .on_click(move |_, window, cx| take.update(cx, |this, cx| this.take_over(window, cx))),
                    ),
            );
        // A zero-height strip along the pane's top edge: the card hangs
        // from it, its bottom 1px above the pane, over the panel's tabs.
        Some(
            deferred(
                div()
                    .absolute()
                    .top(px(-1.))
                    .right(px(27.))
                    .w(px(300.))
                    .h(px(0.))
                    .child(div().absolute().bottom_0().left_0().w_full().occlude().child(popover)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// While the shell starts: what it is starting, and after a while why
    /// that might be slow.
    fn render_starting(&self, cx: &App) -> Option<AnyElement> {
        if self.is_agent() || self.shell_state(cx) != ShellState::Starting {
            return None;
        }
        let t = tokens(cx);
        let view = self.terminal()?.read(cx);
        let shell = self.shell_name(cx).unwrap_or_else(|| view.shell_name());
        let waited = view.started().elapsed();
        let program = self.shell.as_ref().map_or_else(|| shells::default_command().0, |shell| shell.program.clone());
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(16.))
                .py(px(12.))
                .bg(t.panel_bg)
                .child(
                    div().flex().items_center().gap(px(8.)).child(kit::spinner(13., t.text_secondary)).child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .child(format!("Starting {shell} in {}", home_relative(&self.cwd))),
                    ),
                )
                .when(waited >= SLOW_START, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(8.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .child(Icon::new(IconName::RotateCcwClock).size(px(15.)).text_color(t.text_secondary))
                            .child(div().flex_1().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(format!(
                                "Taking longer than usual: {} has been loading for {:.1} s. This is often nvm or conda.",
                                shells::startup_file(&program),
                                waited.as_secs_f32()
                            ))),
                    )
                })
                .into_any_element(),
        )
    }

    /// After the shell exited: the code, the line that failed, and Restart,
    /// the file, Explain.
    fn render_exited(
        panel: &WeakEntity<Self>,
        workspace: &WeakEntity<crate::workspace::Workspace>,
        card: &ExitCard,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let ExitCard { code, shell, failure } = card;
        let code = *code;
        let (restart, explain) = (panel.clone(), panel.clone());
        let workspace = workspace.clone();
        let failed = code != 0;
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(7.))
            .mt(px(8.))
            // Clicks on the card are not a selection of the output.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .px(px(12.))
            .py(px(10.))
            .rounded(px(9.))
            .when(failed, |card| card.bg(with_alpha(t.red, 0x14)).border_1().border_color(with_alpha(t.red, 0x59)))
            .when(!failed, |card| card.bg(t.surface_subtle))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .when(failed, |row| row.child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red)))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(if failed {
                        format!("{shell} exited with code {code}")
                    } else {
                        format!("{shell} exited")
                    })),
            )
            .when_some(failure.as_ref().map(Failure::sentence), |card, sentence| {
                card.child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(sentence))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(2.))
                    .child(Btn::new("dove-shell-restart", "Restart").primary().on_click(move |_, window, cx| {
                        let _ = restart.update(cx, |this, cx| this.restart(window, cx));
                    }))
                    .when_some(failure.as_ref().and_then(|failure| failure.file.clone()), |row, (file, line)| {
                        let label = format!("Open {}:{line}", home_relative(&file));
                        row.child(Btn::new("dove-shell-open", label).on_click(move |_, window, cx| {
                            let file = file.clone();
                            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(file, line, 0, window, cx));
                        }))
                    })
                    .child(div().flex_1())
                    .when(failed, |row| {
                        row.child(explain_button("dove-shell-explain", &t).on_click(move |_, window, cx| {
                            let _ = explain.update(cx, |this, cx| this.explain(&ExplainOutput, window, cx));
                        }))
                    }),
            )
            .into_any_element()
    }

    /// The right-click menu's rows. Its actions run on the terminal, with
    /// the keys it takes them by.
    fn menu_items(entity: &Entity<Self>, window: &Window, cx: &App) -> Vec<MenuItem> {
        let this = entity.read(cx);
        let focus = this.terminal().map(|view| view.read(cx).focus_handle(cx));
        let selected = this.terminal().is_some_and(|view| view.read(cx).selection_text().is_some());
        let id = PanelId::from(entity.entity_id());
        let workspace = this.deps.workspace.clone();
        let workspace_close = workspace.clone();
        let run = |action: fn() -> Box<dyn Action>| {
            let focus = focus.clone();
            move |window: &mut Window, cx: &mut App| {
                if let Some(focus) = &focus {
                    focus.focus(window, cx);
                }
                window.dispatch_action(action(), cx);
            }
        };
        let keys = |action: &dyn Action| focus.as_ref().and_then(|focus| keys_in(action, focus, window));
        vec![
            menus::with_keys(MenuItem::new("Copy"), keys(&input::Copy)).disabled(!selected).on_select(run(|| Box::new(input::Copy))),
            menus::with_keys(MenuItem::new("Paste"), keys(&input::Paste)).on_select(run(|| Box::new(input::Paste))),
            MenuItem::new("Select all").on_select(run(|| Box::new(SelectAllOutput))),
            MenuItem::separator(),
            menus::with_keys(MenuItem::new("Add to chat").icon(IconName::Plus), keys(&AddToChat)).on_select(run(|| Box::new(AddToChat))),
            MenuItem::new("Explain this output").ai().on_select(run(|| Box::new(ExplainOutput))),
            MenuItem::separator(),
            menus::with_keys(MenuItem::new("Clear"), keys(&ClearTerminal)).on_select(run(|| Box::new(ClearTerminal))),
            MenuItem::new("Split terminal").on_select(move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.terminal_in_split(id, window, cx));
            }),
            MenuItem::new("Close terminal").on_select(move |window, cx| {
                let _ = workspace_close.update(cx, |workspace, cx| workspace.close_panel(id, window, cx));
            }),
        ]
    }
}

/// The keys `action` takes in the terminal focused by `focus`, its first
/// binding there ("Ctrl Shift C" rather than the later Shift Insert for
/// Paste).
fn keys_in(action: &dyn Action, focus: &FocusHandle, window: &Window) -> Option<SharedString> {
    let binding = window.bindings_for_action_in(action, focus).into_iter().next()?;
    let parts: Vec<SharedString> = binding.keystrokes().iter().flat_map(|key| Kbd::parts(key.as_keystroke())).collect();
    Some(parts.join(" ").into())
}

/// The window-state key of a terminal's right-click menu.
fn menus_key(entity: &Entity<TerminalPanel>) -> ElementId {
    ElementId::NamedInteger("dove-terminal-menu".into(), entity.entity_id().as_u64())
}

/// A purple "Explain", as AI's buttons are.
fn explain_button(id: &'static str, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .pl(px(9.))
        .pr(px(10.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(with_alpha(t.purple, 0x24))
        .border_1()
        .border_color(with_alpha(t.purple, 0x73))
        .text_size(px(12.))
        .text_color(t.purple)
        .cursor_pointer()
        .hover(|button| button.bg(with_alpha(t.purple, 0x33)))
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        .child("Explain")
}

/// "2.4 s", "3 min".
fn seconds(duration: Duration) -> String {
    let secs = duration.as_secs_f32();
    if secs < 60. { format!("{secs:.1} s") } else { format!("{} min", (secs / 60.).round() as u32) }
}

/// `(failed, total)` from a test run's summary line ("test result:
/// FAILED. 10 passed; 2 failed").
fn failed_tests(lines: &[String]) -> Option<(usize, usize)> {
    let summary = lines.iter().rev().find(|line| line.contains("test result:"))?;
    let count =
        |word: &str| summary.split([';', '.']).find_map(|part| part.trim().strip_suffix(word).and_then(|n| n.trim().parse::<usize>().ok()));
    let passed = count("passed").unwrap_or(0);
    let failed = count("failed")?;
    (failed > 0).then_some((failed, passed + failed))
}

/// What the exited shell's card says, read once when the shell exits.
struct ExitCard {
    code: i32,
    shell: SharedString,
    failure: Option<Failure>,
}

/// What made a shell exit badly, from its last lines.
#[derive(Debug, PartialEq, Eq)]
struct Failure {
    /// The startup file and line that ran it.
    file: Option<(PathBuf, u32)>,
    /// The command that isn't there, when that was it.
    missing: Option<String>,
    /// The line itself, when nothing better can be said.
    line: String,
}

impl Failure {
    fn sentence(&self) -> String {
        match (&self.file, &self.missing) {
            (Some((file, line)), Some(command)) => {
                format!("Line {line} of {} runs {command}, which isn't installed.", home_relative(file))
            }
            _ => self.line.clone(),
        }
    }
}

/// The last line that reads like an error: `path:14: command not found:
/// nvm` (zsh), `path: line 14: nvm: command not found` (bash), else the
/// last line printed.
fn failed_line(lines: &[String]) -> Option<Failure> {
    let last = lines.iter().rev().find(|line| !line.trim().is_empty())?;
    for line in lines.iter().rev() {
        if let Some((head, command)) = line.split_once(": command not found: ") {
            let mut parts = head.rsplitn(2, ':');
            let number = parts.next().and_then(|n| n.trim().parse::<u32>().ok());
            let path = parts.next();
            if let (Some(number), Some(path)) = (number, path) {
                return Some(Failure {
                    file: Some((expand_home(path.trim()), number)),
                    missing: Some(command.trim().to_string()),
                    line: line.clone(),
                });
            }
        }
        if let Some(head) = line.strip_suffix(": command not found")
            && let Some((path_and_line, command)) = head.rsplit_once(": ")
            && let Some((path, number)) = path_and_line.split_once(": line ")
            && let Ok(number) = number.trim().parse::<u32>()
        {
            return Some(Failure {
                file: Some((expand_home(path.trim()), number)),
                missing: Some(command.trim().to_string()),
                line: line.clone(),
            });
        }
    }
    Some(Failure { file: None, missing: None, line: last.trim().to_string() })
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map_or_else(|| PathBuf::from(path), |home| Path::new(&home).join(rest)),
        None => PathBuf::from(path),
    }
}

/// The line an agent's service terminal starts with, as a shell would have
/// shown it ("~/code/dove $ cargo check -p dove-git"): the folder and `$` in
/// `muted`, then the command (its first line). Written to the terminal, so
/// it scrolls with the output.
fn command_line(folder: &str, command: &str, muted: Hsla) -> String {
    let muted = Rgba::from(muted);
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    let command = command.lines().next().unwrap_or_default();
    format!("\x1b[38;2;{};{};{}m{folder} $\x1b[0m {command}\r\n", channel(muted.r), channel(muted.g), channel(muted.b))
}

/// `\n` as `\r\n` (the service writes to a pipe, not a terminal, so nothing
/// turned its line ends into a carriage return and a line feed).
/// `after_cr`: the last byte seen was `\r`, carried across chunks.
fn crlf(bytes: &[u8], after_cr: &mut bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
    for &byte in bytes {
        if byte == b'\n' && !*after_cr {
            out.push(b'\r');
        }
        out.push(byte);
        *after_cr = byte == b'\r';
    }
    out
}

/// Input typed into a service's pane: a pipe has no line discipline, so
/// the line is kept and echoed here and sent on Enter.
struct ServiceLink {
    feed: ServiceFeed,
    echo: mpsc::Sender<StreamEvent>,
    line: Mutex<Vec<u8>>,
}

impl StreamLink for ServiceLink {
    fn write(&self, bytes: &[u8]) {
        let mut line = self.line.lock().unwrap_or_else(PoisonError::into_inner);
        let mut echo = Vec::new();
        for &byte in bytes {
            match byte {
                b'\r' | b'\n' => {
                    echo.extend_from_slice(b"\r\n");
                    line.push(b'\n');
                    let _ = self.feed.write(&line);
                    line.clear();
                }
                // Backspace / Delete.
                0x08 | 0x7f => {
                    if line.pop().is_some() {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                // Other control keys and escape sequences (arrows) mean
                // nothing to a pipe.
                0x00..=0x1f => {}
                _ => {
                    line.push(byte);
                    echo.push(byte);
                }
            }
        }
        if !echo.is_empty() {
            let _ = self.echo.send(StreamEvent::Output(echo));
        }
    }

    fn resize(&self, _columns: u16, _lines: u16) {}
}

impl EventEmitter<PanelEvent> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.view {
            Ok(view) => view.focus_handle(cx),
            Err(_) => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for TerminalPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, cx: &App) -> PanelState {
        let view = self.terminal().map(|view| view.read(cx));
        let cwd = view.and_then(|view| view.working_directory().cloned()).unwrap_or_else(|| self.cwd.clone());
        let size =
            view.map(|view| view.grid_size()).map(|(cols, rows)| (cols as u16, rows as u16)).or_else(|| self.pending_restore.flatten());
        let shell = self.shell.as_ref().map(|shell| (shell.name.to_string(), shell.program.clone(), shell.args.clone()));
        let state = TerminalState { cwd: Some(cwd), session: self.session, daemon: self.daemon.clone(), size, shell };
        panel_state(PANEL_NAME, &state)
    }

    /// Closing the tab closes the daemon block behind it (a folder switch
    /// leaves it running; see [`crate::remote::terminal::removed`]).
    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        crate::remote::terminal::removed(self.session.take(), self.daemon.take(), &self.group, cx);
    }
}

impl Panel for TerminalPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        if self.is_agent() {
            return Some(self.service_label());
        }
        if let Some(meta) = &self.task {
            return Some(meta.label.clone());
        }
        self.shell_name(cx)
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tab_name(cx).unwrap_or_else(|| "Terminal".into())
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ask_to_close(window, cx)
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_hydrated(window, cx);
        let t = tokens(cx);
        let entity = cx.entity();
        match &self.view {
            Ok(view) => {
                let view = view.clone();
                self.sync_request(&view, cx);
                self.sync_exited(&view, cx);
                let owner = self.render_owner(cx);
                let confirm = self.render_confirm(cx);
                let starting = self.render_starting(cx);
                // Keyed state is only reachable while drawing.
                let slot = menus::slot(menus_key(&entity), window, cx);
                div()
                    .id("dove-terminal-pane")
                    .relative()
                    .size_full()
                    .flex()
                    .flex_col()
                    .bg(t.panel_bg)
                    .on_action(cx.listener(Self::add_to_chat))
                    .on_action(cx.listener(Self::explain))
                    .on_action(cx.listener(Self::clear))
                    .on_action(cx.listener(Self::select_all))
                    .children(owner)
                    // The view pads its sides itself; the design's 10px top.
                    .child(div().relative().flex_1().min_h_0().pt(px(4.)).child(view).children(starting))
                    .children(confirm)
                    .on_mouse_down(MouseButton::Right, {
                        let (entity, slot) = (entity.clone(), slot.clone());
                        move |event, window, cx| {
                            cx.stop_propagation();
                            let items = Self::menu_items(&entity, window, cx);
                            menus::open(&slot, 0, items, event.position, Anchor::TopLeft, 260., window, cx);
                        }
                    })
                    .children(menus::overlay(&slot, cx))
                    .into_any_element()
            }
            Err(error) => div()
                .id("terminal-error")
                .track_focus(&self.focus_handle)
                .size_full()
                .flex()
                .flex_col()
                .gap(px(8.))
                .px(px(16.))
                .py(px(10.))
                .bg(t.panel_bg)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(9.))
                        .bg(with_alpha(t.red, 0x14))
                        .border_1()
                        .border_color(with_alpha(t.red, 0x59))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child("The shell could not be started"),
                                ),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(error.clone()))
                        .child(
                            div().flex().child(
                                Btn::new("dove-shell-retry", "Restart")
                                    .primary()
                                    .on_click(move |_, window, cx| entity.update(cx, |this, cx| this.restart(window, cx))),
                            ),
                        ),
                )
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    /// A terminal's banner names the agent it belongs to: the lead when
    /// the task's own agent started it, else the worker, with its kind's
    /// role.
    #[test]
    fn the_banner_names_the_agent_that_owns_the_terminal() {
        let agent = |id: &str, kind: &str| dove_agents::Subagent {
            id: id.into(),
            name: id.to_owned(),
            task: String::new(),
            status: dove_agents::Status::Working,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some(kind.into()),
            node: None,
            isolated: false,
            ran_ms: None,
        };
        let agents = [agent("worker-1", "worker"), agent("reviewer-1", "reviewer")];
        assert_eq!(agent_named(None, &agents), (Role::Worker, SharedString::from("Lead")));
        assert_eq!(agent_named(Some("worker-1"), &agents), (Role::Worker, SharedString::from("worker-1")));
        assert_eq!(agent_named(Some("reviewer-1"), &agents), (Role::Reviewer, SharedString::from("reviewer-1")));
        assert_eq!(agent_named(Some("gone"), &agents), (Role::Worker, SharedString::from("gone")));
    }

    /// The prompt line shows the folder and the command's first line only,
    /// and ends the colour before the command.
    #[test]
    fn a_service_starts_with_its_command_line() {
        let line = command_line("~/code/dove", "cargo check -p dove-git\nsleep 600", hsla(0., 0., 0.5, 1.));
        assert!(line.ends_with("~/code/dove $\x1b[0m cargo check -p dove-git\r\n"), "{line:?}");
        assert!(line.starts_with("\x1b[38;2;128;128;128m"), "{line:?}");
    }

    #[test]
    fn service_output_gets_carriage_returns_once() {
        let mut after_cr = false;
        assert_eq!(crlf(b"a\nb\r\nc\r", &mut after_cr), b"a\r\nb\r\nc\r");
        // The `\r` ended the last chunk: its `\n` is in this one.
        assert_eq!(crlf(b"\nd\n", &mut after_cr), b"\nd\r\n");
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn a_failed_test_run_says_how_many_failed() {
        let output = lines("running 12 tests\ntest a ... FAILED\ntest result: FAILED. 10 passed; 2 failed; 0 ignored");
        assert_eq!(failed_tests(&output), Some((2, 12)));
        assert_eq!(failed_tests(&lines("test result: ok. 12 passed; 0 failed")), None);
    }

    #[test]
    fn a_missing_command_in_a_startup_file_is_named_with_its_line() {
        let zsh = failed_line(&lines("Last login: Tue\n/Users/me/.zshrc:14: command not found: nvm")).unwrap();
        assert_eq!(zsh.file, Some((PathBuf::from("/Users/me/.zshrc"), 14)));
        assert_eq!(zsh.missing.as_deref(), Some("nvm"));
        let bash = failed_line(&lines("/home/me/.bashrc: line 3: conda: command not found")).unwrap();
        assert_eq!(bash.file, Some((PathBuf::from("/home/me/.bashrc"), 3)));
        assert_eq!(bash.missing.as_deref(), Some("conda"));
    }

    #[test]
    fn otherwise_the_last_line_is_the_failure() {
        let failure = failed_line(&lines("starting\nsegmentation fault\n\n")).unwrap();
        assert_eq!(failure, Failure { file: None, missing: None, line: "segmentation fault".into() });
    }

    /// Mock PTY link recording bytes written by `TerminalView`.
    #[derive(Default)]
    struct RecordingLink(Mutex<Vec<u8>>);

    impl StreamLink for RecordingLink {
        fn write(&self, bytes: &[u8]) {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(bytes);
        }

        fn resize(&self, _columns: u16, _lines: u16) {}
    }

    impl RecordingLink {
        fn written(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
        }
    }

    /// Wait until `dove-terminal-stream` has parsed sent output and the GPUI
    /// event loop has processed `AlacEvent::Wakeup` (`TerminalEvent::FirstOutput`).
    fn wait_for_first_output(cx: &gpui_test::TestAppContext, seen: &std::sync::atomic::AtomicBool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !seen.load(std::sync::atomic::Ordering::Acquire) {
            cx.background_executor.run_until_parked();
            if seen.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for TerminalEvent::FirstOutput");
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.background_executor.run_until_parked();
    }

    fn watch_first_output(
        cx: &gpui_test::TestAppContext,
        view: &Entity<TerminalView>,
    ) -> (Arc<std::sync::atomic::AtomicBool>, Subscription) {
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = seen.clone();
        let sub = cx.update(|cx| {
            cx.subscribe(view, move |_, event: &TerminalEvent, _| {
                if matches!(event, TerminalEvent::FirstOutput) {
                    flag.store(true, std::sync::atomic::Ordering::Release);
                }
            })
        });
        (seen, sub)
    }

    /// End-to-end `TerminalView::type_unrun_when_ready`: waits for shell output
    /// and `BRACKETED_PASTE` before flushing, normalizes `\n` to `\r` inside
    /// bracketed paste, falls back to a safe single-line form when bracketed
    /// paste never turns on, and cancels if the user pastes first or the shell
    /// exits.
    #[test]
    fn terminal_view_queues_unrun_command_until_shell_is_ready() {
        let palette = crate::theme::Tokens::dark().terminal_style();

        // 1. Shell enables bracketed paste after startup -> multiline paste uses \r inside CSI 200~..201~.
        let cx = gpui_test::TestAppContext::single();
        // `attach_stream` wakes `events_rx` from the `dove-terminal-stream` OS thread.
        cx.background_executor.allow_parking();
        let link = Arc::new(RecordingLink::default());
        let (tx, rx) = mpsc::channel();
        let view = cx.update(|cx| {
            TerminalView::attach_stream(link.clone(), rx.into_iter(), (80, 24), "bash".into(), None, palette.clone(), cx)
                .expect("attach stream")
        });
        let (first_output, _sub) = watch_first_output(&cx, &view);
        let heredoc = "python - <<'PY'\r\nimport os\nprint(1)\nPY\n".to_owned();
        cx.update(|cx| view.update(cx, |view, cx| view.type_unrun_when_ready(heredoc, cx)));
        cx.background_executor.run_until_parked();
        assert_eq!(link.written(), "", "must not write before shell startup output");

        // Shell prints its prompt and turns on bracketed paste mode.
        tx.send(StreamEvent::Output(b"$ \x1b[?2004h".to_vec())).unwrap();
        wait_for_first_output(&cx, &first_output);
        cx.background_executor.advance_clock(Duration::from_millis(120));
        cx.background_executor.run_until_parked();
        assert_eq!(link.written(), "\x1b[200~python - <<'PY'\rimport os\rprint(1)\rPY\x1b[201~");
        drop(tx);

        // 2. Shell never enables bracketed paste (e.g. pwsh on ConPTY or /bin/sh) -> single-line unrun fallback.
        let cx = gpui_test::TestAppContext::single();
        cx.background_executor.allow_parking();
        let link = Arc::new(RecordingLink::default());
        let (tx, rx) = mpsc::channel();
        let view = cx.update(|cx| {
            TerminalView::attach_stream(link.clone(), rx.into_iter(), (80, 24), "pwsh".into(), None, palette.clone(), cx)
                .expect("attach stream")
        });
        let (first_output, _sub) = watch_first_output(&cx, &view);
        cx.update(|cx| view.update(cx, |view, cx| view.type_unrun_when_ready("$x = 1\nWrite-Host $x\n".into(), cx)));
        tx.send(StreamEvent::Output(b"PS C:\\work> ".to_vec())).unwrap();
        wait_for_first_output(&cx, &first_output);
        cx.background_executor.advance_clock(Duration::from_millis(500));
        cx.background_executor.run_until_parked();
        assert_eq!(link.written(), "Invoke-Expression (@('$x = 1', 'Write-Host $x') -join \"`n\")");
        drop(tx);

        // 3. Manual user paste before readiness cancels the queued command.
        let cx = gpui_test::TestAppContext::single();
        cx.background_executor.allow_parking();
        let link = Arc::new(RecordingLink::default());
        let (tx, rx) = mpsc::channel();
        let view = cx.update(|cx| {
            TerminalView::attach_stream(link.clone(), rx.into_iter(), (80, 24), "bash".into(), None, palette, cx).expect("attach stream")
        });
        let (first_output, _sub) = watch_first_output(&cx, &view);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.type_unrun_when_ready("echo queued\n".into(), cx);
                view.paste("manual", cx);
            })
        });
        tx.send(StreamEvent::Output(b"$ \x1b[?2004h".to_vec())).unwrap();
        wait_for_first_output(&cx, &first_output);
        cx.background_executor.advance_clock(Duration::from_secs(1));
        cx.background_executor.run_until_parked();
        assert_eq!(link.written(), "manual");
        drop(tx);
    }

    #[test]
    fn restored_terminal_tab_stays_dormant_without_spawning_shell() {
        let dir = std::env::temp_dir().join(format!("dove-lazy-term-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            let project = cx.new(|cx| crate::project::Project::new(dir.clone(), cx));
            let deps = PaneDeps { project, workspace: WeakEntity::new_invalid() };
            let shell = Shell { name: "Custom".into(), program: "nonexistent-shell-bin".into(), args: vec!["--flag".into()] };
            let panel =
                cx.new(|cx| TerminalPanel::restored(deps, dir.clone(), Some(42), Some("build-1".into()), Some((120, 32)), Some(shell), cx));
            let term = panel.read(cx);
            assert!(term.is_dormant(), "restored terminal tab must start dormant");
            assert!(term.terminal().is_none(), "dormant terminal tab must not spawn a shell or TerminalView");
            assert_eq!(term.shell_state(cx), ShellState::Running);
            assert_eq!(term.tab_name(cx).as_deref(), Some("Custom"));
            let dumped = term.dump(cx);
            let state: crate::panes::TerminalState = match dumped.info {
                gpui_kit::component::dock::PanelInfo::Panel(v) => serde_json::from_value(v).unwrap(),
                _ => panic!("expected panel info"),
            };
            assert_eq!(state.cwd.as_deref(), Some(dir.as_path()));
            assert_eq!(state.session, Some(42));
            assert_eq!(state.daemon.as_deref(), Some("build-1"));
            assert_eq!(state.size, Some((120, 32)));
            assert_eq!(state.shell, Some(("Custom".into(), "nonexistent-shell-bin".into(), vec!["--flag".into()])));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
