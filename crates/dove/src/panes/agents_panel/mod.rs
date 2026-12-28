//! The Code view's agents panel (frames "Dove IDE · Code view" layer
//! `Agents panel`, "Tasks list · a busy project", "Agents panel · all
//! tasks", "Code view · scrolled up, plan pinned", "Code view · Always
//! allow on", "Agents panel · a long task, context almost full" and the
//! sheets "Agents panel · interactions" and "Chat · message
//! interactions"): the project's tasks, or one task open.
//!
//! The panel draws its own header, so at a side of the editor the dock skin
//! draws it bare ([`PANEL_NAME`] is one of `panes::skin::is_bare`'s) and the
//! header drags it into the editor area, where it is a tab:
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

mod chat;
pub(crate) mod first_chat;
pub(crate) mod flow_pick;
pub(crate) mod held;
pub mod list;
pub(crate) mod model_menu;
mod new_task;
mod no_model;
mod plan;
mod queued;
pub(crate) mod steps;
mod symbol_picker;
mod task_panel;
mod task_view;

use std::{path::PathBuf, sync::Arc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    tooltip::ManagedTooltipExt as _,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

pub(crate) use self::task_view::{held_card, pretty_model};
pub use self::{
    new_task::{NewTask, NewTaskEvent},
    task_panel::task_panel,
    task_view::{Host, TaskView, TaskViewEvent},
};
use crate::{
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    kit::{Btn, Control as _, role_icon},
    panes::{
        PaneDeps,
        agent::{
            code_context::{self, Quote, Source},
            history::{Chat, ChatHistory, ChatHistoryEvent},
        },
        explorer::DraggedEntries,
        panel_state,
    },
    project::NoticeLevel,
    tasks::{self, TaskSummary},
    theme::{Tokens, tokens, with_alpha},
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
        let panel = workspace.update(cx, |workspace, cx| workspace.reveal_agents_panel(window, cx)).ok().flatten().or_else(|| current(cx));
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

/// The session of the task the panel shows, if one is open.
pub fn shown_session(cx: &App) -> Option<Entity<AgentSession>> {
    let view = current(cx)?.read(cx).task.clone()?;
    Some(view.read(cx).session().clone())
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

/// Fork `source` into a `/btw` side thread, optionally sending `text`
/// and `attachments`, and switch the Agents panel to it.
pub fn fork_btw(source: Entity<AgentSession>, text: String, attachments: Vec<dove_agents::Attachment>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        panel.fork_btw(source, text, attachments, window, cx);
    });
}

/// Jump the Agents panel back to the root parent session `root_id` (opening it
/// if open, else resuming it from `dove.db`).
pub fn jump_to_parent(root_id: Arc<str>, window: &mut Window, cx: &mut App) {
    with_panel(window, cx, move |panel, window, cx| {
        panel.jump_to_parent(root_id, window, cx);
    });
}

/// Graduate an unpromoted `/btw` side thread into a standalone task.
pub fn promote_session(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) -> Option<Entity<AgentSession>> {
    let store = AgentStore::global(cx);
    match store.update(cx, |store, cx| store.promote_side_thread(session, cx)) {
        Ok(promoted) => Some(promoted),
        Err(err) => {
            notify(window, cx, NoticeLevel::Error, format!("Couldn't promote side thread: {err:#}"));
            None
        }
    }
}

/// Visual state for a `/btw` thread's live parent back-pill:
/// `(parent_title, dot_color, pill_bg, pill_border, pill_text)`.
pub(super) fn parent_tether_style(root_id: &str, t: &Tokens, cx: &App) -> (SharedString, Hsla, Hsla, Option<Hsla>, Hsla) {
    let store = AgentStore::read_global(cx);
    let Some(parent) = store.session_of_chat(root_id, cx) else {
        return (SharedString::new_static("Main task"), t.text_muted, t.surface_subtle, None, t.text_secondary);
    };
    let title = tasks::title_of(&parent, cx);
    let summary = tasks::summarize(&parent, cx);
    match summary.column {
        tasks::Column::NeedsYou => (title, t.yellow, with_alpha(t.yellow, 0x24), Some(with_alpha(t.yellow, 0x55)), t.yellow),
        tasks::Column::Working => (title, t.blue, t.surface_subtle, None, t.text_secondary),
        tasks::Column::ReadyToReview => (title, t.green, with_alpha(t.green, 0x24), Some(with_alpha(t.green, 0x55)), t.green),
        tasks::Column::Done => (title, t.green, t.surface_subtle, None, t.text_secondary),
    }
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

/// A task's chat as the layout keeps it: where it ran. (Its permission is
/// the chat's own: reopened, it goes on with the one it ran on.)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SavedChat {
    /// The folder it ran in: the project's, or its own task worktree's.
    #[serde(default)]
    folder: Option<PathBuf>,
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
    /// Whether the multi-`/btw` sibling switcher popover is open.
    btw_menu: bool,
    _subscriptions: Vec<Subscription>,
}

/// How wide a chat gets in a panel wider than that.
const COLUMN_WIDTH: Pixels = px(860.);

/// A row of the panel's body: all its width, up to [`COLUMN_WIDTH`] in the
/// middle, so a maximized panel's lines stay short enough to read.
fn column() -> Div {
    div().w_full().max_w(COLUMN_WIDTH).mx_auto()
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
        let new_task = cx.new(|cx| {
            let mut new_task = NewTask::new(deps.project.clone(), window, cx);
            new_task.set_own_drop_target(false, cx);
            new_task
        });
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
                            let parent = view.read(cx).session().read(cx).side_thread_root().cloned();
                            if let Some(root_id) = parent {
                                this.jump_to_parent(root_id, window, cx);
                            } else {
                                this.show_list(window, cx);
                            }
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
            btw_menu: false,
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
                    store.update(cx, |store, cx| store.start_restored(&info, folder, Some(id.clone()), cx))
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
        self.btw_menu = false;
        if let Some(view) = &self.task
            && view.read(cx).session() == &session
        {
            let view = view.clone();
            view.update(cx, |view, cx| view.focus_composer(window, cx));
            return view;
        }
        let view = cx.new(|cx| TaskView::new(session.clone(), Host::CodePanel, window, cx));
        let opened = session.clone();
        self.task_subscription = Some(cx.subscribe_in(&view, window, move |this, _, event: &TaskViewEvent, window, cx| match event {
            TaskViewEvent::Changed => cx.notify(),
            TaskViewEvent::Resume(query) => this.resume(query.clone(), window, cx),
            TaskViewEvent::ResumePick => this.resume_pick(window, cx),
            TaskViewEvent::Btw { text, attachments } => this.fork_btw(opened.clone(), text.clone(), attachments.clone(), window, cx),
            TaskViewEvent::PromoteSideThread => this.promote_side_thread(opened.clone(), window, cx),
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
        self.btw_menu = false;
        self.task = None;
        self.task_subscription = None;
        self.list.update(cx, |list, cx| list.refresh(cx));
        self.new_task.update(cx, |new_task, cx| new_task.focus(window, cx));
        self.save(cx);
        cx.notify();
    }

    #[cfg(automation)]
    pub(crate) fn automation_state(&self, cx: &App) -> Option<serde_json::Value> {
        self.task.as_ref().map(|view| view.read(cx).automation_state())
    }

    /// Fork `source` into a `/btw` side thread (off the UI thread)
    /// and switch the panel to it without touching the running main task.
    fn fork_btw(
        &mut self,
        source: Entity<AgentSession>,
        text: String,
        attachments: Vec<dove_agents::Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.btw_menu = false;
        let (parent_id, cwd) = {
            let s = source.read(cx);
            let Some(id) = s.session_id().cloned() else {
                notify(window, cx, NoticeLevel::Info, "Send a message in this task first before starting a /btw side thread.");
                return;
            };
            (id, s.cwd().to_path_buf())
        };
        let store = AgentStore::global(cx);
        let Some(info) = store.read(cx).startable().cloned() else {
            notify(window, cx, NoticeLevel::Error, "Agents can't start here yet, so /btw can't fork this chat.");
            return;
        };
        let source_permission = tasks::permission(&source, cx);
        let initial_prompt = (!text.trim().is_empty() || !attachments.is_empty()).then_some((text, attachments));
        let this = cx.weak_entity();
        let fork_job = cx.background_executor().spawn(async move { dove_agents::native::fork_side_thread(&parent_id) });
        window
            .spawn(cx, async move |cx| {
                let result = fork_job.await;
                let _ = cx.update(|window, cx| match result {
                    Ok((forked_info, record)) => {
                        let promoted = !record.is_unpromoted();
                        let initial_side = dove_agents::SideThread {
                            root_session_id: (!promoted).then_some(record.root_session_id).flatten(),
                            forked_items: 0,
                            forked_messages: record.forked_messages,
                            promoted,
                        };
                        let session = AgentStore::global(cx)
                            .update(cx, |store, cx| store.start_side_thread(&info, cwd, forked_info.id, initial_side, initial_prompt, cx));
                        if let Some(other) = tasks::other_at_work_in(&session, cx) {
                            notify(window, cx, NoticeLevel::Info, tasks::shared_folder_note(&other));
                        }
                        tasks::seed_permission(&session, source_permission, cx);
                        let _ = this.update(cx, |panel, cx| {
                            panel.open(session, window, cx);
                        });
                    }
                    Err(err) => {
                        notify(window, cx, NoticeLevel::Error, format!("Couldn't fork /btw side thread: {err:#}"));
                    }
                });
            })
            .detach();
    }

    /// Jump back to the parent main session `root_id` (focusing it if open,
    /// else resuming it from `dove.db`).
    fn jump_to_parent(&mut self, root_id: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        self.btw_menu = false;
        let store = AgentStore::global(cx);
        if let Some(open) = store.read(cx).session_of_chat(&root_id, cx) {
            self.open(open, window, cx);
            return;
        }
        let Some(info) = store.read(cx).startable().cloned() else {
            self.show_list(window, cx);
            return;
        };
        let cwd = self.deps.project.read(cx).root().to_path_buf();
        let resumed = store.update(cx, |store, cx| store.start_resumed(&info, cwd, Some(root_id), cx));
        self.open(resumed, window, cx);
    }

    /// Graduate the current `/btw` side thread into a standalone task.
    fn promote_side_thread(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.btw_menu = false;
        if let Some(promoted) = promote_session(&session, window, cx) {
            self.open(promoted, window, cx);
            self.save(cx);
            cx.notify();
        }
    }

    /// Pop a `/btw` side thread out into a `TaskPanel` split and return the
    /// Agents panel to its parent task.
    fn pop_out_btw(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.btw_menu = false;
        let root_id = session.read(cx).side_thread_root().cloned();
        let workspace = self.deps.workspace.clone();
        let _ = workspace.update(cx, |ws, cx| ws.open_btw_in_split(session, window, cx));
        if let Some(root_id) = root_id {
            self.jump_to_parent(root_id, window, cx);
        }
    }

    /// Close/dismiss an active `/btw` side thread (shutting down its backend
    /// immediately while keeping SQLite history in `/resume`).
    fn dismiss_btw(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        let viewing_it = self.task.as_ref().is_some_and(|view| view.read(cx).session() == &session);
        let root_id = session.read(cx).side_thread_root().cloned();
        AgentStore::global(cx).update(cx, |store, cx| store.close(&session, cx));
        if viewing_it {
            if let Some(root_id) = root_id {
                self.jump_to_parent(root_id, window, cx);
            } else {
                self.show_list(window, cx);
            }
        } else {
            let remaining = root_id.as_deref().map_or(0, |root| AgentStore::read_global(cx).side_threads_of(root, cx).len());
            if remaining == 0 {
                self.btw_menu = false;
            }
            cx.notify();
        }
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
            if s.is_unpromoted_side_thread() {
                continue;
            }
            let Some(id) = s.session_id() else { continue };
            if !tasks::belongs(Some(&root), Some(&trees), s.cwd()) {
                continue;
            }
            saved.tasks.push(id.to_string());
            saved.chats.insert(id.to_string(), SavedChat { folder: Some(s.cwd().to_path_buf()) });
        }
        saved.shown = self.task.as_ref().and_then(|view| {
            let s = view.read(cx).session().read(cx);
            if s.is_unpromoted_side_thread() {
                s.side_thread_root().map(|root| root.to_string())
            } else {
                s.session_id().map(|id| id.to_string())
            }
        });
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

    fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let header =
            h_flex().id("agents-panel-header").flex_none().w_full().h(px(44.)).gap(px(8.)).border_b_1().border_color(t.border_subtle);
        let header = match crate::narrow::agents_group(cx) {
            Some(node) => super::skin::agents_handle(header, cx.entity_id().into(), node, window, cx),
            None => header,
        };
        // Sliding over a narrow window's editor, the pin keeps the panel
        // docked (`crate::narrow`).
        let pin = crate::narrow::agents_pin(&t, cx);
        let place = h_flex()
            .flex_none()
            .gap(px(2.))
            .child(crate::narrow::agents_move(&t, window, cx))
            .child(crate::narrow::agents_maximize(&t, cx));
        // Beside a task's title, or the pin, New task is its + alone while
        // the panel is at a side.
        let compact = !crate::narrow::agents_maximized(cx);
        let new_task = if pin.is_some() || (compact && self.task.is_some()) {
            div()
                .id("agents-panel-new-task")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(31.))
                .h(px(23.))
                .rounded(px(7.))
                .bg(t.surface_active)
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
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
                    .child(place)
                    .into_any_element();
            }
            let (running, project) = {
                // Tasks with agents at work, those waiting on you among
                // them (5001's "2 running" over WORKING · 2; 6110 leaves
                // out the question answered with no agents), not one that
                // waits with nothing at work (cut off when dove closed).
                let running = tasks::tasks_of(Some(self.deps.project.read(cx).root()), cx)
                    .iter()
                    .filter(|task| {
                        matches!(task.column, tasks::Column::Working | tasks::Column::NeedsYou)
                            && !task.agents.is_empty()
                            && !list::waits_idle(task)
                    })
                    .count();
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
                .child(place)
                .into_any_element();
        };
        // Showing an unpromoted `/btw` side thread: live parent tether + sibling
        // switcher + Split pop-out button.
        let open_session = view.read(cx).session().clone();
        if view.read(cx).agent().is_none()
            && let Some(root_id) = open_session.read(cx).side_thread_root().cloned()
        {
            let (parent_title, dot_color, pill_bg, pill_border, pill_text) = parent_tether_style(&root_id, &t, cx);
            let title = tasks::title_of(&open_session, cx);
            let siblings = AgentStore::read_global(cx).side_threads_of(&root_id, cx).len();
            let menu_open = self.btw_menu;
            let back_id = root_id.clone();
            let split_session = open_session.clone();
            let narrow = pin.is_some();
            let back_tooltip = format!("Back to {parent_title} (Alt+Left)");
            let back_pill = h_flex()
                .id("agents-panel-btw-back")
                .control(accesskit::Role::Button, format!("Back to {parent_title}"), &t)
                .flex_shrink(1.)
                .min_w(px(48.))
                .max_w(px(if narrow { 96. } else { 118. }))
                .gap(px(4.))
                .py(px(4.))
                .pl(px(5.))
                .pr(px(7.))
                .rounded(px(6.))
                .bg(pill_bg)
                .when_some(pill_border, |this, color| this.border_1().border_color(color))
                .cursor_pointer()
                .hover(|this| this.opacity(0.9))
                .items_center()
                .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(pill_text))
                .child(div().flex_none().size(px(6.)).rounded(px(3.)).bg(dot_color))
                .child(
                    div().min_w_0().truncate().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(pill_text).child(parent_title),
                )
                .managed_tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(back_tooltip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.jump_to_parent(back_id.clone(), window, cx);
                }));
            let title_switcher = h_flex()
                .id("agents-panel-btw-switcher")
                .control(accesskit::Role::Button, "Switch side thread", &t)
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .py(px(3.))
                .px(px(5.))
                .rounded(px(6.))
                .when(menu_open, |this| this.bg(t.surface_active).border_1().border_color(with_alpha(t.purple, 0x66)))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .py(px(1.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(with_alpha(t.purple, 0x24))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.purple)
                        .whitespace_nowrap()
                        .child("btw"),
                )
                .child(div().min_w_0().truncate().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .when(siblings > 0, |this| this.child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.btw_menu = !this.btw_menu;
                    cx.notify();
                }));
            let split_btn: AnyElement = if compact {
                div()
                    .id("agents-panel-btw-split")
                    .control(accesskit::Role::Button, "Open in split", &t)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(27.))
                    .h(px(23.))
                    .rounded(px(7.))
                    .bg(t.surface_active)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .managed_tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Open in split").build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pop_out_btw(split_session.clone(), window, cx);
                    }))
                    .child(Icon::new(IconName::Columns2).size(px(13.)).text_color(t.text_secondary))
                    .into_any_element()
            } else {
                Btn::new("agents-panel-btw-split", "Split")
                    .soft()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pop_out_btw(split_session.clone(), window, cx);
                    }))
                    .into_any_element()
            };
            return header
                .gap(px(6.))
                .pl(px(8.))
                .pr(px(10.))
                .child(back_pill)
                .child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.surface_active))
                .child(title_switcher)
                .child(split_btn)
                .children(pin)
                .child(place)
                .into_any_element();
        }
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
        let side_count = if role.is_none() {
            open_session.read(cx).session_id().map_or(0, |id| AgentStore::read_global(cx).side_threads_of(id, cx).len())
        } else {
            0
        };
        let narrow = pin.is_some();
        let btw_chip = (side_count > 0).then(|| {
            let label = if narrow { SharedString::from(side_count.to_string()) } else { SharedString::from(format!("{side_count} btw")) };
            let tip = if side_count == 1 { "1 side thread".to_owned() } else { format!("{side_count} side threads") };
            h_flex()
                .id("agents-panel-btw-chip")
                .control(accesskit::Role::Button, tip.clone(), &t)
                .flex_none()
                .gap(px(4.))
                .py(px(3.))
                .px(px(6.))
                .rounded(px(6.))
                .bg(with_alpha(t.purple, 0x24))
                .border_1()
                .border_color(with_alpha(t.purple, 0x66))
                .cursor_pointer()
                .hover(|this| this.opacity(0.9))
                .items_center()
                .managed_tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(div().flex_none().size(px(6.)).rounded(px(3.)).bg(t.purple))
                .child(div().whitespace_nowrap().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.purple).child(label))
                .when(!narrow, |this| this.child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(t.purple)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.btw_menu = !this.btw_menu;
                    cx.notify();
                }))
        });
        let hover = t.surface_hover;
        let back_max = if btw_chip.is_some() { 108. } else { 150. };
        let back_button = h_flex()
            .id("agents-panel-back")
            .control(accesskit::Role::Button, format!("Back to {back}"), &t)
            .flex_shrink(1.)
            .min_w_0()
            .max_w(px(back_max))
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
            .child(div().flex_none().w(px(1.)).h(px(16.)).bg(t.surface_active))
            .child(
                h_flex()
                    // An agent's name shows whole; the task's title gives
                    // way to the back button's.
                    .when(role.is_some(), |this| this.flex_none().max_w(px(160.)))
                    .when(role.is_none(), |this| this.flex_1())
                    .min_w_0()
                    .gap(px(6.))
                    .children(role.map(|role| role_icon(role, 13., &t)))
                    .child(div().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title)),
            )
            .when(role.is_some(), |this| this.child(div().flex_1()))
            .children(btw_chip)
            .child(new_task)
            .children(pin)
            .child(place)
            .into_any_element()
    }

    /// Bounded floating switcher popover listing every active `/btw` side
    /// thread anchored to the current main task (or its parent if viewing one).
    fn render_btw_menu(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.btw_menu {
            return None;
        }
        let current = self.task.as_ref()?.read(cx).session().clone();
        let root_id: Arc<str> = match current.read(cx).side_thread_root() {
            Some(root) => root.clone(),
            None => current.read(cx).session_id()?.clone(),
        };
        let store = AgentStore::read_global(cx);
        let parent_session = store.session_of_chat(&root_id, cx);
        let parent_title =
            parent_session.as_ref().map(|parent| tasks::title_of(parent, cx)).unwrap_or_else(|| SharedString::new_static("main task"));
        let threads = store.side_threads_of(&root_id, cx);
        let count_label = SharedString::from(format!("{} active", threads.len()));
        let hover = t.surface_hover;
        let rows: Vec<AnyElement> = threads
            .into_iter()
            .enumerate()
            .map(|(ix, thread)| {
                let is_current = thread == current;
                let title = tasks::title_of(&thread, cx);
                let s = thread.read(cx);
                let working = s.is_working() || s.is_busy();
                let dot_color = if is_current {
                    t.purple
                } else if working {
                    t.blue
                } else {
                    t.green
                };
                let state = if is_current {
                    "Current"
                } else if working {
                    "Working…"
                } else {
                    "Answered"
                };
                let age = tasks::age(s.last_activity().elapsed(), false);
                let meta = SharedString::from(format!("{state} · {age}"));
                let open_t = thread.clone();
                let split_t = thread.clone();
                let close_t = thread.clone();
                h_flex()
                    .id(("btw-menu-row", ix))
                    .w_full()
                    .gap(px(8.))
                    .py(px(6.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .when(is_current, |this| this.bg(t.surface_active))
                    .hover(move |this| this.bg(hover))
                    .cursor_pointer()
                    .items_center()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open(open_t.clone(), window, cx);
                    }))
                    .child(div().flex_none().size(px(7.)).rounded(px(4.)).bg(dot_color))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(if is_current { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .child(div().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child(meta)),
                    )
                    .child(
                        div()
                            .id(("btw-menu-split", ix))
                            .control(accesskit::Role::Button, "Open in split", t)
                            .flex_none()
                            .py(px(2.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(t.surface_subtle)
                            .hover(|this| this.bg(t.surface_hover))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_secondary)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.pop_out_btw(split_t.clone(), window, cx);
                            }))
                            .child("Split"),
                    )
                    .child(
                        div()
                            .id(("btw-menu-close", ix))
                            .control(accesskit::Role::Button, "Dismiss side thread", t)
                            .flex_none()
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .hover(|this| this.bg(t.surface_hover))
                            .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.dismiss_btw(close_t.clone(), window, cx);
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        let new_source = parent_session.unwrap_or(current);
        let new_label = SharedString::from(format!("+ New /btw off {parent_title}"));
        let head_label = SharedString::from(format!("Side threads off {parent_title}"));
        Some(
            div()
                .id("btw-menu-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.btw_menu = false;
                        cx.notify();
                    }),
                )
                .child(
                    div().absolute().top(px(48.)).left(px(8.)).right(px(8.)).flex().justify_end().child(
                        v_flex()
                            .id("btw-menu-card")
                            .w_full()
                            .max_w(px(330.))
                            .min_w_0()
                            .gap(px(4.))
                            .p(px(8.))
                            .rounded(px(10.))
                            .bg(t.popover_bg)
                            .border_1()
                            .border_color(t.border_default)
                            .shadow(t.popover_shadows())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                h_flex()
                                    .w_full()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .gap(px(8.))
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text_muted)
                                            .child(head_label),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.purple)
                                            .child(count_label),
                                    ),
                            )
                            .child(v_flex().id("btw-menu-list").max_h(px(260.)).overflow_y_scroll().gap(px(2.)).children(rows))
                            .child(div().w_full().h(px(1.)).my(px(2.)).bg(t.surface_active))
                            .child(
                                h_flex()
                                    .id("btw-menu-new")
                                    .w_full()
                                    .py(px(6.))
                                    .px(px(8.))
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .hover(move |this| this.bg(hover))
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.blue)
                                            .child(new_label),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.fork_btw(new_source.clone(), String::new(), Vec::new(), window, cx);
                                    })),
                            ),
                    ),
                )
                .into_any_element(),
        )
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

    /// It can take the whole Code view (`Workspace::toggle_agents_maximized`);
    /// the button is in its own header.
    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for AgentsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let panel = v_flex()
            .id("agents-panel")
            .key_context(crate::actions::AGENTS_PANEL_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(t.chrome_bg)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if key.key == "escape" && !key.modifiers.modified() && this.btw_menu {
                    this.btw_menu = false;
                    cx.stop_propagation();
                    cx.notify();
                } else if key.key == "left"
                    && key.modifiers.alt
                    && !key.modifiers.control
                    && !key.modifiers.platform
                    && !key.modifiers.shift
                    && let Some(root_id) = this.task.as_ref().and_then(|view| view.read(cx).session().read(cx).side_thread_root().cloned())
                {
                    cx.stop_propagation();
                    this.jump_to_parent(root_id, window, cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _: &MouseDownEvent, _, cx| cx.set_global(Current(cx.weak_entity()))));
        // First run: nothing to run a task on yet.
        if self.task.is_none()
            && let Some(local) = tasks::no_model(cx)
        {
            return panel.child(no_model::render(local, &t));
        }
        let header = self.render_header(window, cx);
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
                    .id("agents-panel-list-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    // Files dropped anywhere on the panel before a task is open
                    // attach to the new-task composer, matching TaskView.
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.new_task.update(cx, |new_task, cx| new_task.attach_paths(paths.paths().to_vec(), window, cx));
                    }))
                    .on_drop(cx.listener(|this, drag: &DraggedEntries, window, cx| {
                        drag.clear_tree(cx);
                        this.new_task.update(cx, |new_task, cx| new_task.attach_paths(drag.paths().to_vec(), window, cx));
                    }))
                    .child(top)
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .when(overflows, |this| this.pt(px(8.)).border_t_1().border_color(t.border_subtle))
                            .child(column().px(px(10.)).pb(px(10.)).child(self.new_task.clone())),
                    )
                    .child(task_view::drop_target(&t))
                    .into_any_element()
            }
        };
        let body_key = self.task.as_ref().map_or(0u64, |view| view.entity_id().as_u64());
        let body = {
            let enter = crate::motion::duration(std::time::Duration::from_millis(150), cx);
            if enter.is_zero() {
                body
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(body)
                    .with_animation(
                        ElementId::NamedInteger("agents-panel-body".into(), body_key),
                        Animation::new(enter).with_easing(ease_out_quint()),
                        |el, t| el.opacity(t),
                    )
                    .into_any_element()
            }
        };
        // A flow's question from another task, over whatever task is open
        // (sheet 150820 "Answering from the Code tab").
        let open = self.task.as_ref().map(|view| view.read(cx).session().clone());
        let asks = open.as_ref().and_then(|open| crate::flow_runs::ask::panel_strip(Some(open), cx));
        let btw_menu = self.render_btw_menu(&t, cx);
        panel
            .child(header)
            .children(asks)
            .child(body)
            .children(btw_menu)
            .children(self.history.as_ref().map(|(history, _)| history.clone()))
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
    use super::{Saved, SavedChat, restore_folder};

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
    fn a_layout_saved_before_folders_were_kept_still_reads() {
        let saved: Saved = serde_json::from_str(r#"{"tasks":["a","b"],"shown":"b"}"#).unwrap();
        assert_eq!(saved.tasks, ["a", "b"]);
        assert!(saved.chats.is_empty());
        // A layout from when it kept the permission too: the chat keeps it now.
        let saved: Saved = serde_json::from_str(r#"{"tasks":["a"],"chats":{"a":{"folder":"/w/task-x","always_allow":true}}}"#).unwrap();
        assert_eq!(saved.chats["a"], SavedChat { folder: Some("/w/task-x".into()) });
    }
}
