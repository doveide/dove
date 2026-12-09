//! The Code view's agents panel (frames "Dove IDE · Code view" layer
//! `Agents panel`, "Tasks list · a busy project", "Agents panel · all
//! tasks", "Code view · scrolled up, plan pinned", "Code view · Always
//! allow on", "Agents panel · a long task, context almost full" and the
//! sheets "Agents panel · interactions" and "Chat · message
//! interactions"): the project's tasks, or one task open.
//!
//! The panel draws its own header, so the dock skin draws it bare
//! ([`PANEL_NAME`] is one of `panes::skin::is_bare`'s):
//!
//! - with a task open, "‹ All tasks | gutter debounce · + New task" over
//!   the [`TaskView`] (its chat, plan card, approvals and chat box);
//! - with one agent's chat open, "‹ gutter debounce | ✎ Worker";
//! - with the list, "Agents  in dove · 5 running · + New task" over the
//!   [`list::TasksList`] and the new-task box ([`NewTask`]).
//!
//! Everything else in dove reaches the panel through the functions here:
//! the editor sends code to it ([`add_context`], [`ask`], [`give_to`],
//! [`give_to_agent`]), the file tree opens tasks ([`open_task`],
//! [`open_agent`]), Ctrl K asks the shown task ([`shown_task`]). They act
//! on the panel the window shows ([`Current`]), revealing it first.
//!
//! The panel remembers its tasks in the saved layout (their chats' ids in
//! `dove.db`) and reopens them when dove starts again, as soon as the agent
//! can start.

pub mod list;
mod chat;
pub(crate) mod first_chat;
pub(crate) mod flow_pick;
pub(crate) mod model_menu;
mod new_task;
mod no_model;
mod plan;
mod queued;
mod steps;
mod task_panel;
mod symbol_picker;
mod task_view;

use std::{path::PathBuf, sync::Arc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex, v_flex,
    tooltip::ManagedTooltipExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

pub use self::{
    new_task::{NewTask, NewTaskEvent},
    task_panel::task_panel,
    task_view::{Host, TaskView, TaskViewEvent},
};
pub(crate) use self::task_view::pretty_model;
use crate::{
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    kit::{Btn, Control as _, role_icon},
    panes::{
        PaneDeps,
        agent::{
            code_context::{self, Quote, Source},
            history::{Chat, ChatHistory, ChatHistoryEvent},
        },
        panel_state,
    },
    project::NoticeLevel,
    tasks::{self, TaskSummary},
    theme::tokens,
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.agents-panel";

/// Code sent from the editor, the file tree or search: a file, a folder, or
/// lines of a file (`lines`, 1-based and inclusive, with their `text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeRef {
    /// Absolute.
    pub path: PathBuf,
    pub lines: Option<(u32, u32)>,
    /// The lines' text, as the editor holds them.
    pub text: Option<String>,
}

/// The panel the functions below act on: the window's, latest made or
/// focused.
struct Current(WeakEntity<AgentsPanel>);

impl Global for Current {}

/// The panel last used, while its project is the one on screen: each
/// project of a window has its own panel, and a hidden project's isn't
/// the one you see.
fn current(cx: &App) -> Option<Entity<AgentsPanel>> {
    let panel = cx.try_global::<Current>()?.0.upgrade()?;
    let shown = cx.try_global::<PaneDeps>()?.project.entity_id();
    (panel.read(cx).deps.project.entity_id() == shown).then_some(panel)
}

/// Show the Code view with the agents panel, then act on the panel. The
/// workspace is busy while it draws or handles an event, so this runs once
/// the current update is done.
fn with_panel(window: &mut Window, cx: &mut App, then: impl FnOnce(&mut AgentsPanel, &mut Window, &mut Context<AgentsPanel>) + 'static) {
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        let panel = workspace
            .update(cx, |workspace, cx| workspace.reveal_agents_panel(window, cx))
            .ok()
            .flatten()
            .or_else(|| current(cx));
        if let Some(panel) = panel {
            panel.update(cx, |panel, cx| then(panel, window, cx));
        }
    });
}

/// Show `session`'s task in the Code view's agents panel.
pub fn open_task(session: Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        panel.open(session, window, cx);
    });
}

/// Show `session`'s task with its request `approval` in view (a terminal's
/// "Allow it in the Agents panel →").
pub fn show_request(session: Entity<AgentSession>, approval: Arc<str>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        let view = panel.open(session, window, cx);
        view.update(cx, |view, cx| view.show_request(&approval, cx));
    });
}

/// The task the panel shows, if one is open.
pub fn shown_task(cx: &App) -> Option<TaskSummary> {
    let panel = current(cx)?;
    let view = panel.read(cx).task.clone()?;
    Some(tasks::summarize(view.read(cx).session(), cx))
}

/// Whether the panel shows the tasks list, whose rows carry every request
/// with its own Deny / Allow (6110), so no notice needs to.
pub fn lists_tasks(cx: &App) -> bool {
    current(cx).is_some_and(|panel| panel.read(cx).task.is_none())
}

/// Put `code` in the chat box that shows (the open task's, else the new
/// task's) and focus it.
pub fn add_context(code: CodeRef, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| panel.add_context(vec![code], window, cx));
}

/// The tasks list with its new-task box focused, holding `context` (a
/// folder of the file tree, "New task in this folder…").
pub fn new_task_with(context: Vec<CodeRef>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        panel.show_list(window, cx);
        panel.add_context(context, window, cx);
    });
}

/// Put terminal output in the chat box that shows ("Add to chat"): a chip
/// "cargo check · 12 lines", sent as the output under the message.
pub fn add_output(source: SharedString, text: String, window: &mut Window, cx: &mut App) {
    let quote = Quote::text(&source, &text, Source::Output);
    with_panel(window, cx, move |panel, window, cx| match panel.task.clone() {
        Some(view) => view.update(cx, |view, cx| view.add_quote(quote, window, cx)),
        None => panel.new_task.update(cx, |new_task, cx| new_task.add_quote(quote, window, cx)),
    });
}

/// Send `prompt` (about `code`) to the open task; with none open, it starts
/// one.
pub fn ask(prompt: String, code: Option<CodeRef>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        let text = with_code(prompt, code.as_ref(), cx);
        match panel.task.clone() {
            Some(view) => view.update(cx, |view, cx| view.send(text, Vec::new(), window, cx)),
            None => panel.start(text, Vec::new(), window, cx),
        }
    });
}

/// Start a new task given `prompt` about `code` ("Give to an agent",
/// Ctrl+I) and show it. With no prompt ("New task with this code…") the
/// new-task box opens holding the code, for the user to say what to do.
pub fn give_to_agent(prompt: String, code: Option<CodeRef>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        if prompt.trim().is_empty() {
            panel.show_list(window, cx);
            panel.add_context(code.into_iter().collect(), window, cx);
            return;
        }
        let text = with_code(prompt, code.as_ref(), cx);
        panel.start(text, Vec::new(), window, cx);
    });
}

/// Give `prompt` about `code` to agent `agent` of the open task: it reads it
/// at its next step ("Give to an agent › Worker").
pub fn give_to(agent: SharedString, prompt: String, code: Option<CodeRef>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        let Some(view) = panel.task.clone() else { return };
        let text = with_code(prompt, code.as_ref(), cx);
        view.update(cx, |view, cx| view.message_agent(Arc::from(agent.as_ref()), text, window, cx));
    });
}

/// The palette's "Chat history": the project's earlier chats over the
/// panel; picking one opens it as a task.
pub fn show_history(window: &mut Window, cx: &mut App) {
    with_panel(window, cx, |panel, window, cx| panel.show_history(None, window, cx));
}

/// Another chat box's `/resume [text]` (a task chat in a split): see
/// [`AgentsPanel::resume`]; `pick` is its Enter.
pub fn resume(query: Option<String>, pick: bool, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        if pick {
            panel.resume_pick(window, cx);
        } else {
            panel.resume(query, window, cx);
        }
    });
}

/// `prompt` with `code`'s lines under it, as the agent gets them ("Lines
/// 46-48 of `crates/dove-git/src/gutter.rs`:" and the lines); a file or a
/// folder without lines is named by its path.
fn with_code(prompt: String, code: Option<&CodeRef>, cx: &App) -> String {
    let Some(code) = code else { return prompt };
    let place = cx
        .try_global::<PaneDeps>()
        .and_then(|deps| deps.project.read(cx).relative(&code.path))
        .unwrap_or_else(|| code.path.to_string_lossy().into_owned());
    match (code.lines, &code.text) {
        (Some((first, last)), Some(text)) => code_context::text(&[
            code_context::Part::Text(format!("{prompt}\n\n")),
            code_context::Part::Lines(code_context::Excerpt {
                path: place,
                first: first as usize,
                last: last as usize,
                language: crate::panes::language_for(&code.path).to_owned(),
                code: text.trim_end_matches('\n').to_owned(),
                marked: None,
                labelled: true,
            }),
        ]),
        _ => format!("{prompt}\n\n`{place}`"),
    }
}

/// What the layout keeps of the panel.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    /// The tasks' chats (ids in `dove.db`), oldest first.
    #[serde(default)]
    tasks: Vec<String>,
    /// The chat shown, when a task was open.
    #[serde(default)]
    shown: Option<String>,
    /// What each task's chat needs to go on as it was, by its id.
    #[serde(default)]
    chats: std::collections::HashMap<String, SavedChat>,
}

/// A task's chat as the layout keeps it: where it ran and its permission.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedChat {
    /// The folder it ran in: the project's, or its own task worktree's.
    #[serde(default)]
    folder: Option<PathBuf>,
    /// It ran on Always allow; it comes back on Ask otherwise.
    #[serde(default)]
    always_allow: bool,
}

/// Where to reopen a saved task: the folder it ran in, while that folder
/// is still there and is the project's at `root` (inside it, or one of its
/// task worktrees under `trees`). `None` leaves it closed: another
/// project's task, or a task worktree that was removed, never goes on in
/// the project's checkout. A layout saved before folders were kept has
/// none, and reopens it in `root`.
fn restore_folder(folder: Option<&std::path::Path>, root: &std::path::Path, trees: &std::path::Path) -> Option<PathBuf> {
    match folder {
        None => Some(root.to_path_buf()),
        Some(folder) => (tasks::belongs(Some(root), Some(trees), folder) && folder.is_dir()).then(|| folder.to_path_buf()),
    }
}

/// The permission a reopened task goes on with: the one saved for it, else
/// Ask.
fn restored_permission(chat: Option<&SavedChat>) -> tasks::Permission {
    if chat.is_some_and(|chat| chat.always_allow) { tasks::Permission::AlwaysAllow } else { tasks::Permission::Ask }
}

pub struct AgentsPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    list: Entity<list::TasksList>,
    new_task: Entity<NewTask>,
    task: Option<Entity<TaskView>>,
    /// The task last open, for the list's "you're in it".
    last: Option<WeakEntity<AgentSession>>,
    /// Chats to reopen once the agent can start (a restored panel).
    pending: Option<Saved>,
    task_subscription: Option<Subscription>,
    /// The chat history over the panel ([`show_history`]).
    history: Option<(Entity<ChatHistory>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl AgentsPanel {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, None, window, cx)
    }

    /// A panel from the saved layout: it reopens its tasks.
    fn restore(deps: PaneDeps, saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(deps, Some(saved), window, cx)
    }

    fn build(deps: PaneDeps, pending: Option<Saved>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        tasks::init(cx);
        tasks::load_models(cx);
        let this = cx.weak_entity();
        let list = cx.new(|cx| list::TasksList::new(this.clone(), window, cx));
        let new_task = cx.new(|cx| NewTask::new(window, cx));
        let store = AgentStore::global(cx);
        let subscriptions = vec![
            cx.subscribe_in(&new_task, window, |this, _, event: &NewTaskEvent, window, cx| match event {
                NewTaskEvent::Started(session) => {
                    first_chat::done(cx);
                    this.open(session.clone(), window, cx);
                }
                NewTaskEvent::Resume(query) => this.resume(query.clone(), window, cx),
                NewTaskEvent::ResumePick => this.resume_pick(window, cx),
            }),
            cx.subscribe_in(&store, window, |this, _, event: &AgentStoreEvent, window, cx| {
                match event {
                    AgentStoreEvent::Changed => {
                        this.reopen(window, cx);
                        // A closed task's view goes with it.
                        if let Some(view) = &this.task
                            && !AgentStore::read_global(cx).sessions().contains(view.read(cx).session())
                        {
                            this.show_list(window, cx);
                        }
                        tasks::load_models(cx);
                        cx.notify();
                    }
                    AgentStoreEvent::ChatDeleted | AgentStoreEvent::Activity(_) => cx.notify(),
                }
            }),
        ];
        cx.set_global(Current(this));
        let mut panel = Self {
            deps,
            focus_handle: cx.focus_handle(),
            list,
            new_task,
            task: None,
            last: None,
            pending,
            task_subscription: None,
            history: None,
            _subscriptions: subscriptions,
        };
        panel.reopen(window, cx);
        panel
    }

    /// Reopen the saved tasks once the agent can start.
    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = &self.pending else { return };
        let store = AgentStore::global(cx);
        let Some(info) = store.read(cx).startable().cloned() else { return };
        let saved = saved.clone();
        self.pending = None;
        let root = self.deps.project.read(cx).root().to_path_buf();
        let trees = crate::shell::branches::task_trees(&root);
        let mut shown = None;
        for id in &saved.tasks {
            let chat = saved.chats.get(id);
            let id: Arc<str> = id.as_str().into();
            let session = match store.read(cx).session_of_chat(&id, cx) {
                Some(open) => open,
                None => {
                    let Some(folder) = restore_folder(chat.and_then(|chat| chat.folder.as_deref()), &root, &trees) else { continue };
                    let session = store.update(cx, |store, cx| store.start_restored(&info, folder, Some(id.clone()), cx));
                    tasks::set_permission(&session, restored_permission(chat), cx);
                    session
                }
            };
            if saved.shown.as_deref() == Some(&*id) {
                shown = Some(session);
            }
        }
        if let Some(session) = shown {
            self.open(session, window, cx);
        }
    }

    /// Show `session`'s task; its view, new or the one showing it already.
    pub fn open(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> Entity<TaskView> {
        cx.set_global(Current(cx.weak_entity()));
        if let Some(view) = &self.task
            && view.read(cx).session() == &session
        {
            let view = view.clone();
            view.update(cx, |view, cx| view.focus_composer(window, cx));
            return view;
        }
        let view = cx.new(|cx| TaskView::new(session.clone(), Host::CodePanel, window, cx));
        self.task_subscription = Some(cx.subscribe_in(&view, window, |this, _, event: &TaskViewEvent, window, cx| match event {
            TaskViewEvent::Changed => cx.notify(),
            TaskViewEvent::Resume(query) => this.resume(query.clone(), window, cx),
            TaskViewEvent::ResumePick => this.resume_pick(window, cx),
        }));
        self.last = Some(session.downgrade());
        self.task = Some(view.clone());
        view.update(cx, |view, cx| view.focus_composer(window, cx));
        self.save(cx);
        cx.notify();
        view
    }

    /// Show `session`'s task on `agent`'s own chat (a Flock worker by name),
    /// as clicking the agent in its team card or plan does, or on the
    /// task's chat for `None`.
    pub fn open_agent(&mut self, session: Entity<AgentSession>, agent: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.open(session, window, cx);
        if view.read(cx).agent() != agent.as_ref() {
            view.update(cx, |view, cx| view.open_agent(agent, window, cx));
            cx.notify();
        }
    }

    /// Back to the tasks list.
    pub fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task = None;
        self.task_subscription = None;
        self.list.update(cx, |list, cx| list.refresh(cx));
        self.new_task.update(cx, |new_task, cx| new_task.focus(window, cx));
        self.save(cx);
        cx.notify();
    }

    /// "New task": the list with its box focused.
    fn new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        first_chat::done(cx);
        self.show_list(window, cx);
    }

    /// Start a task given `text` and show it.
    fn start(&mut self, text: String, attachments: Vec<dove_agents::Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.new_task.read(cx).options(cx);
        if let Some(session) = tasks::start(text, attachments, options, window, cx) {
            first_chat::done(cx);
            self.open(session, window, cx);
        }
    }

    /// The first launch's greeting shows in this panel (no task open).
    fn greets(&self, cx: &App) -> bool {
        self.task.is_none() && first_chat::shown_for(self.deps.project.read(cx).root(), cx)
    }

    /// Put `code` in the box that shows and focus it.
    fn add_context(&mut self, code: Vec<CodeRef>, window: &mut Window, cx: &mut Context<Self>) {
        match self.task.clone() {
            Some(view) => view.update(cx, |view, cx| view.add_context(code, window, cx)),
            None => self.new_task.update(cx, |new_task, cx| new_task.add_context(code, window, cx)),
        }
    }

    /// The task last opened, for the list's "you're in it".
    pub(crate) fn last_task(&self) -> Option<Entity<AgentSession>> {
        self.last.as_ref().and_then(WeakEntity::upgrade)
    }

    /// Keep the tasks' chats in the saved layout.
    fn save(&self, cx: &mut Context<Self>) {
        cx.emit(PanelEvent::LayoutChanged);
    }

    fn saved(&self, cx: &App) -> Saved {
        if let Some(pending) = &self.pending {
            return pending.clone();
        }
        // This project's tasks only, each with the folder it runs in: the
        // store holds every open project's.
        let root = self.deps.project.read(cx).root().to_path_buf();
        let trees = crate::shell::branches::task_trees(&root);
        let mut saved = Saved::default();
        for session in AgentStore::read_global(cx).sessions() {
            let s = session.read(cx);
            let Some(id) = s.session_id() else { continue };
            if !tasks::belongs(Some(&root), Some(&trees), s.cwd()) {
                continue;
            }
            let always_allow = tasks::permission(session, cx) == tasks::Permission::AlwaysAllow;
            saved.tasks.push(id.to_string());
            saved.chats.insert(id.to_string(), SavedChat { folder: Some(s.cwd().to_path_buf()), always_allow });
        }
        saved.shown = self
            .task
            .as_ref()
            .and_then(|view| view.read(cx).session().read(cx).session_id().map(|id| id.to_string()));
        saved
    }

    /// The chat history over the panel: with no `query`, the caret in its
    /// search field; with one (a chat box's `/resume`), filtered by it.
    fn show_history(&mut self, query: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((history, _)) = &self.history {
            let history = history.clone();
            history.update(cx, |history, cx| match query {
                Some(query) => history.set_query(query, window, cx),
                None => history.focus_search(window, cx),
            });
            return;
        }
        let (root, project) = {
            let project = self.deps.project.read(cx);
            (project.root().to_path_buf(), project.name())
        };
        let current = self.task.as_ref().and_then(|view| view.read(cx).session().read(cx).session_id().cloned());
        let history = cx.new(|cx| ChatHistory::new(root, project, current, query.unwrap_or_default(), query.is_some(), window, cx));
        if query.is_none() {
            history.update(cx, |history, cx| history.focus_search(window, cx));
        }
        let subscription = cx.subscribe_in(&history, window, Self::on_history_event);
        self.history = Some((history, subscription));
        cx.notify();
    }

    /// A chat box's prompt is `/resume [text]` (`Some(text)`): the history
    /// over the panel, filtered by `text`, while the caret stays in the
    /// box. `None`: it stopped being the command, so the history goes.
    fn resume(&mut self, query: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match query {
            Some(query) => self.show_history(Some(&query), window, cx),
            None => {
                if self.history.take().is_some() {
                    cx.notify();
                }
            }
        }
    }

    /// Enter on `/resume`: open the chat the history highlights. Taken
    /// here, before the emptied box puts the history away.
    fn resume_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.history.as_ref().and_then(|(history, _)| history.read(cx).selected_chat());
        if let Some(chat) = chat {
            self.close_history(window, cx);
            self.open_chat(chat, window, cx);
        }
    }

    fn on_history_event(&mut self, _: &Entity<ChatHistory>, event: &ChatHistoryEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ChatHistoryEvent::Open(chat) => {
                let chat = chat.clone();
                self.close_history(window, cx);
                self.open_chat(chat, window, cx);
            }
            ChatHistoryEvent::Dismissed => self.close_history(window, cx),
            ChatHistoryEvent::Deleting(id) => {
                // A task showing it closes first.
                let id = id.clone();
                AgentStore::global(cx).update(cx, |store, cx| store.chat_deleted(id, cx));
            }
            ChatHistoryEvent::Renamed { id, title } => {
                if let Some(open) = AgentStore::read_global(cx).session_of_chat(id, cx) {
                    let title = title.clone();
                    open.update(cx, |session, cx| session.rename(title, cx));
                }
            }
        }
    }

    /// Put the history away; the caret goes back to the box that shows.
    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history = None;
        match self.task.clone() {
            Some(view) => view.update(cx, |view, cx| view.focus_composer(window, cx)),
            None => self.new_task.update(cx, |new_task, cx| new_task.focus(window, cx)),
        }
        cx.notify();
    }

    /// Open an earlier chat as a task: the one showing it already, else
    /// the chat resumed in its folder.
    fn open_chat(&mut self, chat: Chat, window: &mut Window, cx: &mut Context<Self>) {
        let store = AgentStore::global(cx);
        let session = match store.read(cx).session_of_chat(&chat.id, cx) {
            Some(open) => open,
            None => {
                let Some(info) = store.read(cx).startable().cloned() else {
                    notify(window, cx, NoticeLevel::Error, "Agents can't start here yet, so the chat can't be reopened");
                    return;
                };
                let cwd = if chat.cwd.is_dir() { chat.cwd.clone() } else { self.deps.project.read(cx).root().to_path_buf() };
                store.update(cx, |store, cx| store.start_resumed(&info, cwd, Some(chat.id), cx))
            }
        };
        self.open(session, window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let header = h_flex()
            .flex_none()
            .w_full()
            .h(px(44.))
            .gap(px(8.))
            .border_b_1()
            .border_color(t.veil(0x0f));
        // Sliding over a narrow window's editor: New task is its + alone,
        // and the pin keeps the panel docked (`crate::narrow`).
        let pin = crate::narrow::agents_pin(&t, cx);
        let new_task = if pin.is_some() {
            div()
                .id("agents-panel-new-task")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(31.))
                .h(px(23.))
                .rounded(px(7.))
                .bg(t.veil(0x12))
                .cursor_pointer()
                .hover(|this| this.bg(t.veil(0x1a)))
                .control(gpui_kit::accesskit::Role::Button, "New task", &t)
                .managed_tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("New task").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.new_task(window, cx)))
                .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text))
                .into_any_element()
        } else {
            Btn::new("agents-panel-new-task", "New task")
                .soft()
                .icon(IconName::Plus)
                .on_click(cx.listener(|this, _, window, cx| this.new_task(window, cx)))
                .into_any_element()
        };
        let Some(view) = self.task.clone() else {
            if self.greets(cx) {
                return header
                    .pl(px(14.))
                    .pr(px(12.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("New chat"))
                    .child(div().flex_1())
                    .child(new_task)
                    .children(pin)
                    .into_any_element();
            }
            let (running, project) = {
                // Tasks with agents at work, those waiting on you among
                // them (5001's "2 running" over WORKING · 2; 6110 leaves
                // out the question answered with no agents).
                let running = tasks::tasks_of(Some(self.deps.project.read(cx).root()), cx).iter().filter(|task| matches!(task.column, tasks::Column::Working | tasks::Column::NeedsYou) && !task.agents.is_empty()).count();
                (running, self.deps.project.read(cx).name())
            };
            return header
                .pl(px(14.))
                .pr(px(10.))
                .child(Icon::new(IconName::Bot).size(px(19.)).text_color(t.text_secondary))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Agents"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(format!("in {project} · {running} running"))),
                )
                .child(div().flex_1())
                .child(new_task)
                .children(pin)
                .into_any_element();
        };
        let (back, title, role) = {
            let view = view.read(cx);
            let task = tasks::title_of(view.session(), cx);
            let session = view.session().read(cx);
            match view.agent() {
                Some(agent) => {
                    let found = tasks::find_agent(session.subagents(), agent);
                    let role = found.map(tasks::agent_role).unwrap_or(crate::kit::Role::Worker);
                    let name = found.map_or_else(|| SharedString::from(agent.to_string()), |found| SharedString::from(found.name.clone()));
                    (task, name, Some(role))
                }
                None => (SharedString::new_static("All tasks"), task, None),
            }
        };
        let hover = t.veil(0x0d);
        let back_button = h_flex()
            .id("agents-panel-back")
            .control(accesskit::Role::Button, format!("Back to {back}"), &t)
            .min_w_0()
            .max_w(px(150.))
            .gap(px(4.))
            .py(px(4.))
            .pr(px(8.))
            .pl(px(4.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(
                div()
                    .flex_none()
                    .size(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text_secondary)),
            )
            .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text_secondary).child(back))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                let Some(view) = this.task.clone() else { return };
                if view.read(cx).agent().is_some() {
                    view.update(cx, |view, cx| view.open_agent(None, window, cx));
                    cx.notify();
                } else {
                    this.show_list(window, cx);
                }
            }));
        header
            .pl(px(8.))
            .pr(px(10.))
            .child(back_button)
            .child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.veil(0x1f)))
            .child(
                h_flex()
                    // An agent's name shows whole; the task's title gives
                    // way to the back button's.
                    .when(role.is_some(), |this| this.flex_none().max_w(px(160.)))
                    .when(role.is_none(), |this| this.flex_1())
                    .min_w_0()
                    .gap(px(6.))
                    .children(role.map(|role| role_icon(role, 13., &t)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(title),
                    ),
            )
            .when(role.is_some(), |this| this.child(div().flex_1()))
            .child(new_task)
            .children(pin)
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for AgentsPanel {}

impl Focusable for AgentsPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.task {
            Some(view) => view.focus_handle(cx),
            None => self.new_task.focus_handle(cx),
        }
    }
}

impl BasePanel for AgentsPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, cx: &App) -> PanelState {
        panel_state(PANEL_NAME, &self.saved(cx))
    }
}

impl Panel for AgentsPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Agents".into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Agents"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let panel = v_flex()
            .id("agents-panel")
            .key_context(crate::actions::AGENTS_PANEL_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(t.chrome_bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _: &MouseDownEvent, _, cx| cx.set_global(Current(cx.weak_entity()))),
            );
        // First run: nothing to run a task on yet.
        if self.task.is_none()
            && let Some(local) = tasks::no_model(cx)
        {
            return panel.child(no_model::render(local, &t));
        }
        let header = self.render_header(cx);
        let body = match &self.task {
            Some(view) => div().flex_1().min_h_0().w_full().child(view.clone()).into_any_element(),
            None => {
                // A list longer than the panel scrolls under a hairline
                // above the box (6110); a short one ends in space (5001).
                let overflows = self.list.read(cx).overflows();
                let top = if self.greets(cx) {
                    let this = cx.weak_entity();
                    let on_try = move |text: &'static str, window: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| this.start(text.to_string(), Vec::new(), window, cx));
                    };
                    first_chat::render(self.deps.project.read(cx), on_try, &t, cx)
                } else {
                    div().flex_1().min_h_0().w_full().child(self.list.clone()).into_any_element()
                };
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(top)
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .px(px(10.))
                            .pb(px(10.))
                            .when(overflows, |this| this.pt(px(8.)).border_t_1().border_color(t.veil(0x0f)))
                            .child(self.new_task.clone()),
                    )
                    .into_any_element()
            }
        };
        // A flow's question from another task, over whatever task is open
        // (sheet 150820 "Answering from the Code tab").
        let open = self.task.as_ref().map(|view| view.read(cx).session().clone());
        let asks = open.as_ref().and_then(|open| crate::flow_runs::ask::panel_strip(Some(open), cx));
        panel.child(header).children(asks).child(body).children(self.history.as_ref().map(|(history, _)| history.clone()))
    }
}

/// Restore the panel from a saved layout.
pub(crate) fn register(cx: &mut App) {
    gpui_kit::component::dock::register_panel(cx, PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let saved = match context.info() {
            gpui_kit::component::dock::PanelInfo::Panel(value) => serde_json::from_value(value.clone()).unwrap_or_default(),
            _ => Saved::default(),
        };
        gpui_kit::component::dock::panel_handle(cx.new(|cx| AgentsPanel::restore(deps, saved, window, cx)))
    });
    task_panel::register(cx);
}

#[cfg(test)]
mod tests {
    use super::{Saved, SavedChat, restore_folder, restored_permission};
    use crate::tasks::Permission;

    #[test]
    fn a_restored_task_goes_on_in_the_folder_it_ran_in() {
        let dir = std::env::temp_dir().join(format!("dove-restore-folder-{}", std::process::id()));
        let (root, trees) = (dir.join("project"), dir.join("task-trees"));
        let (worktree, gone, other) = (trees.join("task-gutter"), trees.join("task-merged"), dir.join("other-project"));
        for folder in [&root, &worktree, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        assert_eq!(restore_folder(Some(&worktree), &root, &trees), Some(worktree.clone()), "its own worktree, not the checkout");
        assert_eq!(restore_folder(Some(&root.join("crates")), &root, &trees), None, "a folder that is gone stays closed");
        assert_eq!(restore_folder(Some(&gone), &root, &trees), None, "a removed worktree never falls back to the checkout");
        assert_eq!(restore_folder(Some(&other), &root, &trees), None, "another project's task");
        assert_eq!(restore_folder(Some(&root), &root, &trees), Some(root.clone()));
        assert_eq!(restore_folder(None, &root, &trees), Some(root.clone()), "a layout saved before folders were kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restored_task_keeps_its_permission_and_else_asks() {
        let always = SavedChat { folder: None, always_allow: true };
        assert_eq!(restored_permission(Some(&always)), Permission::AlwaysAllow);
        assert_eq!(restored_permission(Some(&SavedChat::default())), Permission::Ask);
        assert_eq!(restored_permission(None), Permission::Ask, "nothing saved: Ask, not the default");
    }

    #[test]
    fn a_layout_saved_before_folders_were_kept_still_reads() {
        let saved: Saved = serde_json::from_str(r#"{"tasks":["a","b"],"shown":"b"}"#).unwrap();
        assert_eq!(saved.tasks, ["a", "b"]);
        assert!(saved.chats.is_empty());
        let saved: Saved = serde_json::from_str(r#"{"tasks":["a"],"chats":{"a":{"folder":"/w/task-x","always_allow":true}}}"#).unwrap();
        assert_eq!(saved.chats["a"], SavedChat { folder: Some("/w/task-x".into()), always_allow: true });
    }
}
