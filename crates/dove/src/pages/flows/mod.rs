//! The Flows page (frame "Dove IDE · Agents · Flows"): what the board's
//! Tasks | Flows switch shows in the Agents view. The flows of the project
//! (`.dove/flows`, shared through git) and the user's own, each a card with
//! its graph drawn small, how it starts and what it uses, how often it ran
//! and what a run costs, the one new tasks use; describing a flow for AI to
//! build; Import (Add a flow: from a link, a file or pasted); New flow; the
//! templates (a few here, all nine on their own page, "Start from a
//! template").

pub mod add;
pub mod conflict;
pub mod data;
pub mod default_team;
mod dialog;
pub mod first_run;
mod gallery_view;
mod git;
pub mod project_trust;
pub mod pulled;
pub mod share;
pub mod thumb;
pub mod versions;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dove_flow::{Flow, project, store::FlowStore};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, WindowExt as _,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::data::{DEFAULT_TEAM_SUMMARY, Entry, FlowRef, Loaded, Models};
use crate::{
    agents::{AgentSession, AgentSessionEvent, AgentStore, AgentStoreEvent},
    kit::{Control as _, Menu, MenuEvent, MenuItem, dot},
    panes::PaneDeps,
    project::NoticeLevel,
    tasks,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

pub use dialog::{is_open as dialog_open, overlay};

/// The projects (by folder) whose Agents view shows Flows rather than the
/// board, and whether the next showing of the Agents view asked for Flows.
#[derive(Default)]
struct Shown {
    roots: std::collections::HashSet<PathBuf>,
    requested: bool,
}

impl Global for Shown {}

/// Whether the Agents view of the project at `root` shows Flows.
pub fn shown(root: &Path, cx: &App) -> bool {
    cx.try_global::<Shown>().is_some_and(|shown| shown.roots.contains(root))
}

/// Show the Flows page (or the board) in the Agents view of the project in
/// front; another project's stays as it was.
pub fn show(flows: bool, cx: &mut App) {
    let Some(root) = cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf()) else { return };
    show_in(root, flows, cx);
}

/// [`show`] in the Agents view of the project at `root`.
pub fn show_in(root: PathBuf, flows: bool, cx: &mut App) {
    let shown = cx.default_global::<Shown>();
    if flows {
        shown.roots.insert(root);
    } else {
        shown.roots.remove(&root);
    }
    cx.refresh_windows();
}

/// The Agents view comes to the front (Ctrl 2, its tab, a notice's Open
/// task): from another view it shows the board, where what you type next
/// starts a task, unless what brought it there asked for Flows ([`open`]).
/// `in_front`: it already showed.
pub fn entering(in_front: bool, cx: &mut App) {
    let requested = cx.try_global::<Shown>().is_some_and(|shown| shown.requested);
    if requested {
        cx.default_global::<Shown>().requested = false;
    } else if !in_front {
        show(false, cx);
    }
}

/// The Agents view on Flows: the board's "Flows", the flow chip's "Edit
/// flows", the flow editor's "‹ Flows".
pub fn open(window: &mut Window, cx: &mut App) {
    show(true, cx);
    cx.default_global::<Shown>().requested = true;
    if let Some(page) = cx.try_global::<Current>().and_then(|current| current.0.upgrade()) {
        page.update(cx, |page, cx| page.go(Route::List, cx));
    }
    window.dispatch_action(Box::new(crate::actions::ShowAgentsView), cx);
}

/// "See all 9 templates": the Agents view on the templates.
pub fn open_templates(window: &mut Window, cx: &mut App) {
    open(window, cx);
    if let Some(page) = cx.try_global::<Current>().and_then(|current| current.0.upgrade()) {
        page.update(cx, |page, cx| page.go(Route::Templates, cx));
    }
}

/// The page last drawn (one per window's Agents view).
struct Current(WeakEntity<FlowsPage>);

impl Global for Current {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    List,
    Templates,
}

/// The four templates the list offers, in the design's order.
const LIST_TEMPLATES: [&str; 4] = ["fix-failing-tests", "port-a-file", "nightly-updates", "explain-a-codebase"];

/// The describe box's suggestions.
const SUGGESTIONS: [&str; 4] = [
    "Opus thinks, DeepSeek writes the code",
    "Two models answer, a third picks",
    "Ask Opus yes or no before anything is pushed",
    "Use IDA to pull functions out, then explain them",
];

struct Renaming {
    at: FlowRef,
    original: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct FlowsPage {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    pub(crate) route: Route,
    search: Entity<InputState>,
    query: SharedString,
    describe: Entity<InputState>,
    pub(crate) gallery: gallery_view::GalleryState,
    loaded: Option<Loaded>,
    pub(crate) models: Models,
    loading: Option<Task<()>>,
    /// What the project's flow folder looked like at the last read (names
    /// and times), to read again when git or an editor changes it.
    stamp: Vec<(PathBuf, std::time::SystemTime)>,
    menu: Option<(Entity<Menu>, Subscription)>,
    renaming: Option<Renaming>,
    /// The project's tasks running a flow now, each with its flow's id
    /// ([`crate::flow_runs::running_flow`]). Kept as tasks change, so
    /// drawing the cards looks at no other task.
    running: Vec<(Arc<str>, Entity<AgentSession>)>,
    watched: HashMap<EntityId, Subscription>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

/// The page asks for the live graph of a task (a card's Watch live): the
/// Agents view it is in opens it.
pub struct OpenGraph(pub Entity<AgentSession>);

impl EventEmitter<OpenGraph> for FlowsPage {}

impl FlowsPage {
    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search flows"));
        let describe = cx
            .new(|cx| InputState::new(window, cx).placeholder("Describe a flow: who does what, with which model, and what each one sees"));
        let gallery = gallery_view::GalleryState::new(window, cx);
        let mut subscriptions = vec![
            cx.subscribe(&search, |this, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    this.query = input.read(cx).value();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&describe, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.build_described(window, cx);
                }
            }),
        ];
        subscriptions.extend(gallery.subscriptions(window, cx));
        if let Some(library) = crate::flow_triggers::FlowLibrary::global(cx) {
            subscriptions.push(cx.observe(&library, |this, _, cx| this.reload(cx)));
        }
        // The roles are read after the page first draws (and again when one is
        // set or a provider connects): what each card's models are follows them.
        subscriptions.push(cx.observe_global::<crate::ai::models::Roles>(|this, cx| {
            this.models = Models::read(cx);
            cx.notify();
        }));
        subscriptions.push(cx.subscribe(&AgentStore::global(cx), |this, _, event: &AgentStoreEvent, cx| {
            if matches!(event, AgentStoreEvent::Changed) {
                this.watch_tasks(cx);
            }
        }));
        // The project's folder, every few seconds while dove is open: a pull
        // or an edit in another program shows without a click.
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let Ok(root) = this.update(cx, |this, cx| this.root(cx)) else { break };
                let stamp = cx.background_executor().spawn(async move { stamp(root.as_deref()) }).await;
                if this
                    .update(cx, |this, cx| {
                        if this.stamp != stamp {
                            this.reload(cx)
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut page = Self {
            deps,
            focus_handle: cx.focus_handle(),
            route: Route::List,
            search,
            query: SharedString::default(),
            describe,
            gallery,
            loaded: None,
            models: Models::read(cx),
            loading: None,
            stamp: Vec::new(),
            menu: None,
            renaming: None,
            running: Vec::new(),
            watched: HashMap::new(),
            _subscriptions: subscriptions,
            _poll: poll,
        };
        page.reload(cx);
        page
    }

    pub(crate) fn root(&self, cx: &App) -> Option<PathBuf> {
        let project = self.deps.project.read(cx);
        (!project.is_none()).then(|| project.root().to_path_buf())
    }

    pub(crate) fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        self.route = route;
        self.menu = None;
        self.renaming = None;
        cx.notify();
    }

    /// Follow every open task, and read which run a flow: when a task opens
    /// or closes, and when the page reads its project again.
    fn watch_tasks(&mut self, cx: &mut Context<Self>) {
        let sessions = AgentStore::read_global(cx).sessions().to_vec();
        self.watched.retain(|id, _| sessions.iter().any(|session| session.entity_id() == *id));
        for session in &sessions {
            self.watched.entry(session.entity_id()).or_insert_with(|| {
                cx.subscribe(session, |this, session, event: &AgentSessionEvent, cx| {
                    if matches!(
                        event,
                        AgentSessionEvent::StatusChanged | AgentSessionEvent::NeedsYouChanged | AgentSessionEvent::FlowChanged
                    ) {
                        this.task_changed(&session, cx);
                    }
                })
            });
        }
        let root = self.root(cx);
        self.running = sessions
            .into_iter()
            .filter_map(|session| Some((crate::flow_runs::running_flow(session.read(cx), root.as_deref())?.clone(), session)))
            .collect();
        cx.notify();
    }

    /// `session`'s task started, finished or went on: a flow's run says so
    /// many times a second, so only this task is read, and the page redraws
    /// only when it runs another flow than before, or none.
    fn task_changed(&mut self, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        let now = crate::flow_runs::running_flow(session.read(cx), self.root(cx).as_deref()).cloned();
        let known = self.running.iter().position(|(_, task)| task == session);
        if known.map(|ix| &self.running[ix].0) == now.as_ref() {
            return;
        }
        if let Some(ix) = known {
            self.running.remove(ix);
        }
        self.running.extend(now.map(|flow| (flow, session.clone())));
        cx.notify();
    }

    /// The tasks running flow `id` now.
    fn tasks_running(&self, id: &str) -> Vec<Entity<AgentSession>> {
        self.running.iter().filter(|(flow, _)| **flow == *id).map(|(_, task)| task.clone()).collect()
    }

    /// A card's Watch live: the live graph of the task running flow `id`;
    /// with several, a list of them to pick from.
    fn watch_live(&mut self, id: &str, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.tasks_running(id);
        if let [task] = running.as_slice() {
            cx.emit(OpenGraph(task.clone()));
            return;
        }
        if running.is_empty() {
            return;
        }
        let page = cx.entity().downgrade();
        let mut items = vec![MenuItem::section("Watch live")];
        items.extend(running.into_iter().map(|task| {
            let page = page.clone();
            let title = crate::pages::agents::summary(&tasks::title_of(&task, cx), WATCH_TITLE_CHARS);
            MenuItem::new(title).icon(IconName::Workflow).detail(tasks::column_of(&task, cx).label()).on_select(move |_, cx| {
                let _ = page.update(cx, |_, cx| cx.emit(OpenGraph(task.clone())));
            })
        }));
        self.open_menu(items, WATCH_MENU_W, position, window, cx);
    }

    /// List `entries`, as if they were read.
    #[cfg(test)]
    pub(crate) fn list(&mut self, entries: Vec<Entry>, cx: &mut Context<Self>) {
        self.loading = None;
        self.loaded = Some(Loaded { entries, ..Loaded::default() });
        cx.notify();
    }

    /// Read every flow again (off the UI thread).
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.watch_tasks(cx);
        let root = self.root(cx);
        let agent_dir = dove_agents::native::agent_dir();
        self.models = Models::read(cx);
        let read = cx.background_executor().spawn(async move {
            let builtin = dove_flow::default_flow(&dove_flow::default::bundled(), false);
            let loaded = data::load(agent_dir.as_deref(), root.as_deref(), builtin);
            let stamp = stamp(root.as_deref());
            (loaded, stamp)
        });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let (loaded, stamp) = read.await;
            let _ = this.update(cx, |this, cx| {
                this.loaded = Some(loaded);
                this.stamp = stamp;
                this.loading = None;
                cx.notify();
            });
        }));
    }

    /// How `at` relates to the project and global default flow.
    fn default_state(&self, at: &FlowRef) -> default_team::DefaultState {
        match self.loaded.as_ref() {
            Some(loaded) => default_team::status_of(&at.index_id(), &loaded.index, loaded.project_key.as_deref()),
            None => default_team::DefaultState { used_here: false, project_override: false, global_default: false },
        }
    }

    // Actions.

    /// Open a flow: the editor (a project flow whose file git left with
    /// conflict markers: the change-by-change merge); the Default team's
    /// roles in Settings.
    pub(crate) fn edit(at: &FlowRef, window: &mut Window, cx: &mut App) {
        let Some(workspace) = workspace(cx) else { return };
        match at.clone() {
            FlowRef::Builtin => window.defer(cx, move |window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_settings_at(crate::settings::registry::Page::Agents, Some("agents.team.header"), window, cx);
                });
            }),
            FlowRef::User(id) => window.defer(cx, move |window, cx| {
                workspace.update(cx, |workspace, cx| workspace.open_flow_editor(id, window, cx));
            }),
            FlowRef::Project(path) if conflict::conflicted(&path) => conflict::open(path, window, cx),
            FlowRef::Project(path) => window.defer(cx, move |window, cx| {
                workspace.update(cx, |workspace, cx| workspace.open_project_flow(path, window, cx));
            }),
        }
    }

    /// A new flow from `flow` (a template, a copy, the empty one), saved in
    /// the project when one is open, else the user's; then opened.
    pub(crate) fn create(&mut self, flow: Flow, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let made = match &root {
            Some(root) => project::create(root, &flow).map(FlowRef::Project).map_err(|error| error.to_string()),
            None => match dove_agents::native::agent_dir() {
                Some(dir) => FlowStore::open(&dir).create(flow).map(|flow| FlowRef::User(flow.id)).map_err(|error| error.to_string()),
                None => Err("no configuration folder".into()),
            },
        };
        match made {
            Ok(at) => {
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                self.reload(cx);
                Self::edit(&at, window, cx);
            }
            Err(error) => notify(window, cx, NoticeLevel::Error, format!("The flow couldn't be saved: {error}")),
        }
    }

    /// "New flow": an empty flow in the editor, saved only by its Save flow.
    fn new_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut flow) = dove_flow::templates::template("blank") else { return };
        flow.name = "New flow".into();
        flow.template = None;
        let Some(workspace) = workspace(cx) else { return };
        window.defer(cx, move |window, cx| workspace.update(cx, |workspace, cx| workspace.open_unsaved_flow(flow, None, window, cx)));
    }

    /// "Describe a flow": AI builds it from the words (the flow editor's
    /// Build with AI).
    fn build_described(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.describe.read(cx).value().trim().to_string();
        let Some(workspace) = workspace(cx).filter(|_| !prompt.is_empty()) else { return };
        self.describe.update(cx, |input, cx| input.set_value("", window, cx));
        window.defer(cx, move |window, cx| workspace.update(cx, |workspace, cx| workspace.build_flow_with_ai(prompt, window, cx)));
    }

    fn suggest(&mut self, text: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.describe.update(cx, |input, cx| input.set_value(text, window, cx));
        let focus = self.describe.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    /// The flow at `at` is this project's default (all projects', with none
    /// open).
    fn use_as_default(&mut self, at: &FlowRef, window: &mut Window, cx: &mut Context<Self>) {
        if default_team::set_project_default(self.root(cx).as_deref(), &at.index_id(), window, cx) {
            self.reload(cx);
        }
    }

    fn start_rename(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        if entry.at == FlowRef::Builtin || entry.flow.is_none() || entry.conflicted {
            return;
        }
        self.menu = None;
        let original = entry.name.clone();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Flow name").default_value(original.clone()));
        let focus_input = input.clone();
        window.defer(cx, move |window, cx| {
            focus_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(window, cx),
            _ => {}
        });
        self.renaming = Some(Renaming { at: entry.at.clone(), original, input, _subscription: subscription });
        cx.notify();
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else { return };
        let next = renaming.input.read(cx).value().trim().to_owned();
        if next.is_empty() || next == renaming.original {
            cx.notify();
            return;
        }
        let saved: Result<(), String> = match &renaming.at {
            FlowRef::Builtin => Ok(()),
            FlowRef::User(id) => match dove_agents::native::agent_dir() {
                Some(dir) => {
                    let store = FlowStore::open(&dir);
                    store.load(id).map_err(|e| e.to_string()).and_then(|mut flow| {
                        flow.name = next.clone();
                        store.save(&mut flow).map_err(|e| e.to_string())
                    })
                }
                None => Err("no configuration folder".into()),
            },
            FlowRef::Project(path) => project::read(path).map_err(|e| e.to_string()).and_then(|mut flow| {
                flow.name = next.clone();
                flow.rev = flow.rev.wrapping_add(1);
                project::save(path, &flow).map_err(|e| e.to_string())
            }),
        };
        match saved {
            Ok(()) => {
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                self.reload(cx);
            }
            Err(error) => notify(window, cx, NoticeLevel::Error, format!("The flow couldn't be renamed: {error}")),
        }
        cx.notify();
    }

    fn duplicate(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flow) = entry.flow.as_deref() else { return };
        let mut copy = flow.clone();
        copy.name = format!("{} copy", flow.name);
        if entry.at == FlowRef::Builtin {
            copy = dove_flow::templates::template("flock").unwrap_or(copy);
            copy.name = format!("{} copy", data::DEFAULT_TEAM);
        }
        self.create(copy, window, cx);
    }

    /// Deletes the flow; Undo puts it back.
    fn delete(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let name = entry.name.clone();
        let undo: Box<dyn Fn(&mut App)> = match &entry.at {
            FlowRef::Builtin => return,
            FlowRef::User(id) => {
                let Some(dir) = dove_agents::native::agent_dir() else { return };
                let store = FlowStore::open(&dir);
                if let Err(error) = store.delete(id) {
                    notify(window, cx, NoticeLevel::Error, format!("{name} couldn't be deleted: {error}"));
                    return;
                }
                crate::flow_triggers::FlowLibrary::set_index_global(store.index(), cx);
                let id = id.clone();
                Box::new(move |_| {
                    let _ = FlowStore::open(&dir).restore(&id);
                })
            }
            FlowRef::Project(path) => {
                let text = std::fs::read(path).unwrap_or_default();
                if let Err(error) = project::delete(path) {
                    notify(window, cx, NoticeLevel::Error, format!("{name} couldn't be deleted: {error}"));
                    return;
                }
                if let Some(root) = self.root(cx)
                    && let Some(dir) = dove_agents::native::agent_dir()
                {
                    let store = FlowStore::open(&dir);
                    let key = dove_flow::store::project_key(&root);
                    if store.index().project_override(&key) == Some(&entry.at.index_id())
                        && let Ok(index) = default_team::clear_project_override_in(&dir, &root)
                    {
                        crate::flow_triggers::FlowLibrary::set_index_global(index, cx);
                    }
                }
                let path = path.clone();
                Box::new(move |_| {
                    let _ = dove_flow::store::write_atomic(&path, &text);
                })
            }
        };
        crate::flow_triggers::FlowLibrary::refresh_global(cx);
        self.reload(cx);
        let undo = std::rc::Rc::new(undo);
        let page = cx.entity().downgrade();
        let notification = gpui_kit::component::notification::Notification::new().autohide(true).content(move |_, _, cx| {
            let t = tokens(cx);
            let (undo, page) = (undo.clone(), page.clone());
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().text_size(px(12.5)).text_color(t.text).child(format!("Deleted {name}")))
                .child(crate::kit::Btn::new("flow-deleted-undo", "Undo").on_click(move |_, _, cx| {
                    undo(cx);
                    crate::flow_triggers::FlowLibrary::refresh_global(cx);
                    let _ = page.update(cx, |page, cx| page.reload(cx));
                }))
                .into_any_element()
        });
        window.push_notification(notification, cx);
    }

    /// "Export as a file…": the flow's JSON wherever the user picks.
    pub(crate) fn export(flow: Arc<Flow>, cx: &mut App) {
        let home = dove_os::paths::home_dir().unwrap_or_default();
        let suggested = format!("{}.json", project::slug(&flow.name));
        let picked = cx.prompt_for_new_path(&home, Some(&suggested));
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(path))) = picked.await else { return };
            let text = dove_flow::to_json(&flow);
            let written = cx.background_executor().spawn(async move { dove_flow::store::write_atomic(&path, text.as_bytes()) }).await;
            if let Err(error) = written {
                cx.update(|cx| {
                    if let Some(window) = cx.active_window() {
                        let _ = window.update(cx, |_, window, cx| {
                            notify(window, cx, NoticeLevel::Error, format!("The flow wasn't exported: {error}"))
                        });
                    }
                });
            }
        })
        .detach();
    }

    fn open_menu(&mut self, items: Vec<MenuItem>, width: f32, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopRight, window, cx).width(width));
        let subscription = cx.subscribe(&menu, |this, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                cx.notify();
            }
        });
        let focus = menu.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// A card's ⋯ menu.
    fn entry_menu(&mut self, entry: Entry, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let refusal = if entry.at == FlowRef::Builtin {
            None
        } else if entry.conflicted {
            Some("merge conflict".into())
        } else {
            default_team::flow_refusal(entry.flow.as_deref())
        };
        let call = |page: &WeakEntity<Self>, entry: &Entry, act: fn(&mut Self, &Entry, &mut Window, &mut Context<Self>)| {
            let (page, entry) = (page.clone(), entry.clone());
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| act(page, &entry, window, cx));
            }
        };
        let mut items = Vec::new();
        if entry.at != FlowRef::Builtin && entry.flow.is_some() {
            let at = entry.at.clone();
            items.push(MenuItem::new("Edit").icon(IconName::Pencil).on_select(move |window, cx| Self::edit(&at, window, cx)));
            if !entry.conflicted {
                items.push(MenuItem::new("Rename").icon(IconName::PencilLine).on_select(call(&page, &entry, Self::start_rename)));
            }
        }
        if entry.at == FlowRef::Builtin {
            let at = entry.at.clone();
            items.push(
                MenuItem::new("Change who does what").icon(IconName::Pencil).on_select(move |window, cx| Self::edit(&at, window, cx)),
            );
        }
        if entry.flow.is_some() {
            let changed = page.clone();
            let on_changed: default_team::OnChanged = std::rc::Rc::new(move |_, cx| {
                let _ = changed.update(cx, |page, cx| page.reload(cx));
            });
            items.extend(default_team::default_menu_items(&entry.at, refusal, self.root(cx), Some(on_changed), cx));
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Duplicate").icon(IconName::Copy).on_select(call(&page, &entry, Self::duplicate)));
        }
        if let (Some(flow), false) = (entry.flow.clone(), entry.at == FlowRef::Builtin) {
            let text = dove_flow::to_json(&flow);
            items.push(MenuItem::new("Export as a file…").icon(IconName::ArrowDown).on_select(move |_, cx| Self::export(flow.clone(), cx)));
            items.push(
                MenuItem::new("Copy as text")
                    .icon(IconName::Copy)
                    .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
            );
            if let Some(root) = self.root(cx) {
                let (at, page) = (entry.at.clone(), page.clone());
                let label = if matches!(at, FlowRef::Project(_)) { "Keep it just for me" } else { "Move into this project" };
                items.push(MenuItem::new(label).on_select(move |window, cx| {
                    share::move_flow(&at, &root, window, cx);
                    let _ = page.update(cx, |page, cx| page.reload(cx));
                }));
            }
        }
        if let FlowRef::Project(path) = &entry.at {
            let path = path.clone();
            items.push(MenuItem::new("Open the file").icon(IconName::FileText).on_select(move |window, cx| {
                window.dispatch_action(Box::new(crate::actions::ShowCodeView), cx);
                crate::pages::changes::reveal_file(&path, None, window, cx);
            }));
        }
        if entry.at != FlowRef::Builtin {
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Delete").icon(IconName::Trash).danger().on_select(call(&page, &entry, Self::delete)));
        }
        self.open_menu(items, default_team::MENU_W, position, window, cx);
    }

    fn new_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let act = |page: &WeakEntity<Self>, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let page = page.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| act(page, window, cx));
            }
        };
        let items = vec![
            MenuItem::new("Empty flow").icon(IconName::Plus).on_select(act(&page, Self::new_empty)),
            MenuItem::new("From a template…").icon(IconName::LayoutGrid).on_select(act(&page, |page, _, cx| page.go(Route::Templates, cx))),
            MenuItem::new("Describe it to AI…").icon(IconName::Sparkles).ai().on_select(act(&page, |page, window, cx| {
                let focus = page.describe.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            })),
            MenuItem::separator(),
            MenuItem::new("Import…").icon(IconName::ArrowDown).on_select(move |window, cx| add::open(None, window, cx)),
        ];
        self.open_menu(items, 270., position, window, cx);
    }

    // Drawing.

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        div()
            .flex()
            .flex_none()
            .w_full()
            .h(px(52.))
            .items_center()
            .gap(px(12.))
            .px(px(16.))
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(tasks_flows_switch(true, &t))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("Who works on a task, with which model, and in what order."),
            )
            .child(search_field(&self.search, 220., 28., &t))
            .child(
                div()
                    .id("flows-import")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(27.))
                    .pl(px(10.))
                    .pr(px(11.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .child(Icon::new(IconName::ArrowDown).size(px(12.)).text_color(t.text))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Import"))
                    .on_click(|_, window, cx| add::open(None, window, cx)),
            )
            .child(
                div()
                    .id("flows-new")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(28.))
                    .pl(px(10.))
                    .pr(px(8.))
                    .rounded(px(7.))
                    .bg(t.text)
                    .cursor_pointer()
                    .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.chrome_bg))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.chrome_bg).child("New flow"))
                    .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.chrome_bg))
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                        let at = event.position();
                        this.new_menu(point(at.x + px(14.), at.y + px(16.)), window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_describe(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .gap(px(10.))
            .py(px(14.))
            .px(px(16.))
            .rounded(px(12.))
            .bg(with_alpha(t.purple, 0x0f))
            .border_1()
            .border_color(with_alpha(t.purple, 0x47))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(28.))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.describe).appearance(false).px_0().py_0().text_size(px(13.5))))
                    .child(
                        div()
                            .id("flows-describe-send")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .rounded(px(8.))
                            .bg(t.text)
                            .cursor_pointer()
                            .child(Icon::new(IconName::ArrowUp).size(px(14.)).text_color(t.chrome_bg))
                            .on_click(cx.listener(|this, _, window, cx| this.build_described(window, cx))),
                    ),
            )
            .child(div().flex().flex_wrap().items_center().gap(px(8.)).children(SUGGESTIONS.iter().enumerate().map(|(ix, text)| {
                div()
                    .id(("flows-suggestion", ix))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(25.))
                    .pl(px(9.))
                    .pr(px(10.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(with_alpha(t.purple, 0x59))
                    .cursor_pointer()
                    .hover(|this| this.bg(with_alpha(t.purple, 0x14)))
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(*text))
                    .on_click(cx.listener(move |this, _, window, cx| this.suggest(text, window, cx)))
            })))
            .into_any_element()
    }

    fn render_card(&self, ix: usize, entry: &Entry, state: default_team::DefaultState, thumb_w: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (icon, hue) = data::look(&entry.at, entry.flow.as_deref());
        let blocker = entry.flow.as_deref().and_then(|flow| data::blocker(flow, &self.models));
        let problem = entry.error.clone().map(|error| format!("Couldn't open · {error}")).or(blocker);
        let badge = default_team::card_badge(state);
        let runnable = entry.at == FlowRef::Builtin || default_team::flow_refusal(entry.flow.as_deref()).is_none();
        let can_set_default = !state.used_here && runnable && !entry.conflicted && self.renaming.as_ref().is_none_or(|r| r.at != entry.at);
        let border = if problem.is_some() {
            with_alpha(t.red, 0x80)
        } else if entry.conflicted {
            with_alpha(t.orange, 0x80)
        } else if state.used_here {
            with_alpha(t.blue, 0x73)
        } else {
            t.border_subtle
        };
        let summary = match (&entry.at, entry.flow.as_deref()) {
            (FlowRef::Builtin, _) => DEFAULT_TEAM_SUMMARY.to_owned(),
            (_, Some(flow)) if !flow.summary.trim().is_empty() => flow.summary.clone(),
            (_, Some(flow)) => dove_flow::store::describe(flow),
            (_, None) => String::new(),
        };
        let meta = entry.flow.as_deref().map(|flow| {
            let cost = entry.average.unwrap_or_else(|| crate::flow_editor::models::run_cost(flow));
            format!("{} · about {} a run", data::shape(flow, &self.models), data::money(cost))
        });
        let running = entry.flow.as_deref().and_then(|flow| self.render_running(ix, flow, cx));
        let at = entry.at.clone();
        let set_default_at = entry.at.clone();
        let menu_entry = entry.clone();
        let card_group: SharedString = format!("flow-card-{ix}").into();
        div()
            .id(("flow-card", ix))
            .group(card_group.clone())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap(px(10.))
            .py(px(14.))
            .px(px(16.))
            .rounded(px(12.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_subtle.blend(t.raised_bg)))
            .on_click(move |_, window, cx| Self::edit(&at, window, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(tile(icon, hue, 30., 8., &t))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(match self.renaming.as_ref().filter(|r| r.at == entry.at) {
                                        Some(renaming) => div()
                                            .id(("flow-card-rename", ix))
                                            .flex_1()
                                            .min_w_0()
                                            .h(px(24.))
                                            .px(px(6.))
                                            .flex()
                                            .items_center()
                                            .rounded(px(5.))
                                            .bg(t.input_bg)
                                            .border_1()
                                            .border_color(t.accent)
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(|_, _, cx| cx.stop_propagation())
                                            .child(Input::new(&renaming.input).appearance(false).px_0().py_0().text_size(px(13.5)))
                                            .into_any_element(),
                                        None => div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child(entry.name.clone())
                                            .into_any_element(),
                                    })
                                    .when_some(badge.filter(|_| self.renaming.as_ref().is_none_or(|r| r.at != entry.at)), |this, badge| {
                                        let (bg, fg) = if badge.active() {
                                            (with_alpha(t.blue, 0x2e), t.blue)
                                        } else {
                                            (t.surface_subtle, t.text_secondary)
                                        };
                                        this.child(
                                            div()
                                                .flex()
                                                .flex_none()
                                                .items_center()
                                                .h(px(15.))
                                                .px(px(6.))
                                                .rounded(px(4.))
                                                .bg(bg)
                                                .text_size(px(10.5))
                                                .text_color(fg)
                                                .child(badge.label()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .h(px(30.))
                                    .overflow_hidden()
                                    .line_clamp(2)
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .text_color(t.text_muted)
                                    .child(summary),
                            ),
                    )
                    // Over the end of the name, beside ⋯: in the row it would
                    // take the name's room on every card.
                    .when(can_set_default, |this| {
                        this.relative().child(
                            div()
                                .id(("flow-card-use-default", ix))
                                .absolute()
                                .top(px(0.))
                                .right(px(28.))
                                .invisible()
                                .group_hover(card_group.clone(), |style| style.visible())
                                .flex()
                                .flex_none()
                                .items_center()
                                .h(px(22.))
                                .px(px(7.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(t.border_strong)
                                .bg(t.raised_bg)
                                .text_size(px(11.))
                                .text_color(t.text_secondary)
                                // Opaque: the name is under it.
                                .hover(|style| style.bg(t.raised_bg.blend(t.surface_hover)).text_color(t.text))
                                .whitespace_nowrap()
                                .child(default_team::use_as_default(self.root(cx).is_some()))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.use_as_default(&set_default_at, window, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id(("flow-card-menu", ix))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.))
                            .rounded(px(5.))
                            .hover(|this| this.bg(t.surface_hover))
                            .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_muted))
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                let at = event.position();
                                this.entry_menu(menu_entry.clone(), point(at.x + px(11.), at.y + px(14.)), window, cx);
                            })),
                    ),
            )
            .child(div().w_full().h(px(108.)).overflow_hidden().child(match entry.flow.as_deref() {
                Some(flow) => thumb::thumbnail(flow, thumb_w, 108., &self.models, &BTreeMap::new(), true, cx),
                None => div().size_full().rounded(px(8.)).bg(t.well_bg).into_any_element(),
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(14.))
                    .text_size(px(11.5))
                    .child(div().truncate().text_color(t.text_muted).children(meta))
                    .child(div().flex_1())
                    .map(|this| match problem {
                        Some(problem) => this.child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap(px(5.))
                                .child(Icon::new(IconName::TriangleAlert).flex_none().size(px(12.)).text_color(t.red))
                                .child(div().truncate().text_color(t.red).child(problem)),
                        ),
                        None if entry.conflicted => this.child(
                            div()
                                .flex()
                                .min_w_0()
                                // Whole, unless it shares the line with the running pill.
                                .when(running.is_none(), |this| this.flex_none())
                                .items_center()
                                .gap(px(5.))
                                .child(Icon::new(IconName::GitCompare).flex_none().size(px(12.)).text_color(t.orange))
                                .child(div().truncate().text_color(t.orange).child("Both of you changed it · Solve the merge")),
                        ),
                        None if running.is_some() => this,
                        None => this.children(data::used(entry.runs).map(|used| div().text_color(t.text_faint).child(used))),
                    })
                    .children(running),
            )
            .into_any_element()
    }

    /// What a card says while tasks run its flow: click for the task's live
    /// graph. Nothing while none does.
    fn render_running(&self, ix: usize, flow: &Flow, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let count = self.tasks_running(flow.id.as_str()).len();
        let label: SharedString = running_label(count)?.into();
        let id = flow.id.clone();
        Some(
            div()
                .id(("flow-card-running", ix))
                .debug_selector(|| format!("flow-card-running-{}", flow.id.as_str()))
                .control(gpui_kit::accesskit::Role::Button, label.clone(), &t)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                // Taller than its line, which stays as high as without it.
                .h(px(20.))
                .my(px(-3.))
                .px(px(7.))
                .rounded(px(6.))
                .bg(with_alpha(t.blue, 0x22))
                .border_1()
                .border_color(with_alpha(t.blue, 0x55))
                .cursor_pointer()
                .hover(|this| this.bg(with_alpha(t.blue, 0x38)))
                .whitespace_nowrap()
                .child(dot(t.blue))
                .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label))
                .when(count > 1, |this| this.child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_secondary)))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let at = event.position();
                    this.watch_live(id.as_str(), point(at.x + px(11.), at.y + px(14.)), window, cx);
                }))
                .into_any_element(),
        )
    }

    fn render_blank(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        div()
            .id("flows-blank")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h(px(150.))
            .items_center()
            .justify_center()
            .gap(px(6.))
            .rounded(px(12.))
            .border_1()
            .border_dashed()
            .border_color(t.border_default)
            .cursor_pointer()
            .hover(|this| this.bg(t.surface_hover))
            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.text_secondary))
            .child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Start from an empty flow"))
            .on_click(cx.listener(|this, _, window, cx| this.new_empty(window, cx)))
            .into_any_element()
    }

    fn render_list(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let list = list_layout(f32::from(window.viewport_size().width));
        let entries: Vec<Entry> = self
            .loaded
            .as_ref()
            .map_or_else(Vec::new, |loaded| loaded.entries.iter().filter(|entry| data::matches(entry, &self.query)).cloned().collect());
        let total = self.loaded.as_ref().map_or(0, |loaded| loaded.entries.len());
        let mut cells: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| self.render_card(ix, entry, self.default_state(&entry.at), list.thumb_w, cx))
            .collect();
        if self.query.trim().is_empty() {
            cells.push(self.render_blank(cx));
        }
        // A responsive grid, so every column shares the width evenly and each
        // thumbnail lays out to fit its card without overflowing.
        let grid = (!cells.is_empty())
            .then(|| div().grid().grid_cols(list.flow_cols).items_stretch().gap_x(px(CARD_GAP_X)).gap_y(px(10.)).w_full().children(cells));
        let label = if self.query.trim().is_empty() {
            format!("YOUR FLOWS · {total}")
        } else {
            format!("YOUR FLOWS · {} OF {total}", entries.len())
        };
        div()
            .id("flows-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(22.))
            .py(px(22.))
            .px(px(BODY_PAD_X))
            .overflow_y_scroll()
            .child(self.render_describe(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(10.))
                    .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(label))
                    .when(self.loaded.is_none(), |this| {
                        this.child(div().text_size(px(12.5)).text_color(t.text_muted).child("Reading your flows…"))
                    })
                    .when(self.loaded.is_some() && entries.is_empty() && !self.query.trim().is_empty(), |this| {
                        this.child(
                            div().text_size(px(12.5)).text_color(t.text_muted).child(format!("No flow matches “{}”.", self.query.trim())),
                        )
                    })
                    .children(grid),
            )
            .child(self.render_list_templates(list.template_cols, cx))
            .into_any_element()
    }

    fn render_list_templates(&self, cols: u16, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let count = dove_flow::gallery::GALLERY.len();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("START FROM A TEMPLATE"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("flows-all-templates")
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .cursor_pointer()
                            .child(div().text_size(px(12.)).text_color(t.blue).child(format!("See all {count} templates")))
                            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.blue))
                            .on_click(cx.listener(|this, _, _, cx| this.go(Route::Templates, cx))),
                    ),
            )
            .child(div().grid().grid_cols(cols).gap(px(12.)).w_full().children(LIST_TEMPLATES.iter().filter_map(|id| {
                let entry = dove_flow::gallery::GALLERY.iter().find(|entry| entry.id == *id)?;
                let (icon, hue) = data::template_look(id);
                Some(
                    div()
                        .id(SharedString::from(format!("flows-template-{id}")))
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(10.))
                        .py(px(10.))
                        .px(px(12.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(t.border_subtle)
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .child(tile(icon, hue, 26., 8., &t))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(entry.name),
                                )
                                .child(
                                    div()
                                        .h(px(32.))
                                        .overflow_hidden()
                                        .line_clamp(2)
                                        .text_size(px(11.5))
                                        .line_height(px(16.))
                                        .text_color(t.text_muted)
                                        .child(entry.short),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.gallery.chosen = gallery_view::Chosen::Dove(id);
                            this.go(Route::Templates, cx);
                        })),
                )
            })))
            .into_any_element()
    }
}

impl Focusable for FlowsPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FlowsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        cx.set_global(Current(cx.entity().downgrade()));
        let t = tokens(cx);
        let body = match self.route {
            Route::List => {
                div().flex().flex_col().size_full().child(self.render_header(cx)).child(self.render_list(window, cx)).into_any_element()
            }
            Route::Templates => self.render_templates(window, cx),
        };
        div()
            .id("flows-page")
            .key_context("FlowsPage")
            .track_focus(&self.focus_handle)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.panel_bg)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    if this.renaming.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                    } else if this.route == Route::Templates {
                        this.go(Route::List, cx);
                        cx.stop_propagation();
                    }
                }
            }))
            .child(body)
            .when_some(self.menu.as_ref(), |this, (menu, _)| this.child(crate::kit::menu_overlay(menu, cx)))
    }
}

// Shared pieces.

/// What a card says of the tasks running its flow; nothing for none.
fn running_label(tasks: usize) -> Option<String> {
    match tasks {
        0 => None,
        1 => Some("Running · Watch live".into()),
        n => Some(format!("{n} tasks running")),
    }
}

/// The list of the tasks running a flow: its width, and how much of a
/// title fits beside where the task stands.
const WATCH_MENU_W: f32 = 330.;
const WATCH_TITLE_CHARS: usize = 32;

pub(crate) fn workspace(cx: &App) -> Option<Entity<crate::workspace::Workspace>> {
    cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade())
}

/// The banner over a project flow file (`.dove/flows/*.json`) in the code
/// editor: "This is a Dove flow." with Open as a graph; with git's conflict
/// markers in it, the change-by-change merge instead.
pub fn file_banner(path: &Path, cx: &App) -> Option<AnyElement> {
    if !project::is_flow_file(path) {
        return None;
    }
    let t = tokens(cx);
    let conflicted = conflict::conflicted(path);
    let (words, more, action) = if conflicted {
        ("Both of you changed this flow.", "Pick a side for each change rather than each line.", "Solve the merge")
    } else {
        ("This is a Dove flow.", "Edits here show up in the graph too.", "Open as a graph")
    };
    let path = path.to_path_buf();
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .w_full()
            .px(px(12.))
            .py(px(8.))
            .bg(with_alpha(t.orange, 0x14))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(Icon::new(if conflicted { IconName::GitCompare } else { IconName::GitFork }).size(px(13.)).text_color(t.orange))
            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(words))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_muted).child(more))
            .child(div().flex_1())
            .child(
                div()
                    .id("flow-file-open-graph")
                    .flex()
                    .items_center()
                    .h(px(21.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.text)
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.chrome_bg)
                    .cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .child(action)
                    .on_click(move |_, window, cx| {
                        if conflicted {
                            conflict::open(path.clone(), window, cx);
                        } else {
                            FlowsPage::edit(&FlowRef::Project(path.clone()), window, cx);
                        }
                    }),
            )
            .into_any_element(),
    )
}

/// The project's folder, then the file names and times of its flow folder:
/// a project opening after the page, or a flow file changing, makes a new stamp.
fn stamp(root: Option<&Path>) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Some(root) = root else { return Vec::new() };
    let mut out = vec![(root.to_path_buf(), std::time::SystemTime::UNIX_EPOCH)];
    let Ok(entries) = std::fs::read_dir(project::dir(root)) else { return out };
    let mut files: Vec<(PathBuf, std::time::SystemTime)> =
        entries.filter_map(Result::ok).filter_map(|entry| Some((entry.path(), entry.metadata().ok()?.modified().ok()?))).collect();
    files.sort();
    out.extend(files);
    out
}

/// "Tasks | Flows": the board's switch, `flows` on.
pub fn tasks_flows_switch(flows: bool, t: &Tokens) -> AnyElement {
    let option = |id: &'static str, label: &'static str, on: bool| {
        div()
            .id(id)
            .control(gpui_kit::accesskit::Role::Tab, label, t)
            .aria_selected(on)
            .flex()
            .items_center()
            .h(px(24.))
            .px(px(12.))
            .rounded(px(6.))
            .text_size(px(13.))
            .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::SEMIBOLD).text_color(t.text))
            .when(!on, |this| this.text_color(t.text_secondary).cursor_pointer().hover(|this| this.bg(t.surface_hover)))
            .child(label)
    };
    div()
        .id("tasks-flows")
        .role(gpui_kit::accesskit::Role::TabList)
        .aria_label("Tasks or flows")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(8.))
        .bg(t.surface_subtle)
        .child(option("show-tasks", "Tasks", !flows).on_click(|_, _, cx| show(false, cx)))
        .child(option("show-flows", "Flows", flows).on_click(|_, window, cx| open(window, cx)))
        .into_any_element()
}

/// A search box: icon, input, `w`×`h`.
pub(crate) fn search_field(input: &Entity<InputState>, w: f32, h: f32, t: &Tokens) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .w(px(w))
        .h(px(h))
        .px(px(10.))
        .rounded(px(7.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(t.border_subtle)
        .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
        .child(div().flex_1().min_w_0().child(Input::new(input).appearance(false).px_0().py_0().text_size(px(12.5))))
        .into_any_element()
}

/// An icon on its hue's tile.
pub(crate) fn tile(icon: IconName, hue: data::Hue, size: f32, radius: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(radius))
        .bg(hue.tile(t))
        .child(Icon::new(icon).size(px((size / 2.).round())).text_color(hue.color(t)))
}

/// The design's small buttons (23 tall, 12 px words).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Outline,
    /// Light fill, dark words ("Install", "Restore").
    Light,
    /// Blue fill ("Add flow", "Use this template").
    Blue,
}

pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, look: Look, t: &Tokens) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(23.))
        .rounded(px(6.))
        .text_size(px(12.))
        .cursor_pointer()
        .whitespace_nowrap();
    match look {
        Look::Outline => {
            base.px(px(10.)).border_1().border_color(t.border_strong).text_color(t.text).hover(|this| this.bg(t.surface_hover))
        }
        Look::Light => base.px(px(9.)).bg(t.text).text_color(t.chrome_bg).font_weight(FontWeight::SEMIBOLD).hover(|this| this.opacity(0.9)),
        Look::Blue => {
            base.px(px(9.)).bg(t.accent).text_color(t.on_accent).font_weight(FontWeight::SEMIBOLD).hover(|this| this.opacity(0.9))
        }
    }
    .child(label.into())
}

/// Horizontal padding of the Flows list body and gap between cards.
const BODY_PAD_X: f32 = 28.;
const CARD_GAP_X: f32 = 14.;
/// Horizontal chrome inside a flow card (`px(16.)` padding + `1px` border on each side).
const CARD_CHROME_X: f32 = 34.;
/// Minimum inner thumbnail width before dropping a grid column.
const MIN_THUMB_W: f32 = 290.;

/// Responsive grid geometry for the Flows list at the current window width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ListLayout {
    pub flow_cols: u16,
    pub thumb_w: f32,
    pub template_cols: u16,
}

pub(crate) fn list_layout(viewport_width: f32) -> ListLayout {
    let body_inner = (viewport_width - BODY_PAD_X * 2.).max(0.);
    let thumb_for = |cols: u16| ((body_inner - CARD_GAP_X * f32::from(cols.saturating_sub(1))) / f32::from(cols) - CARD_CHROME_X).floor();
    let flow_cols = if thumb_for(3) >= MIN_THUMB_W {
        3
    } else if thumb_for(2) >= MIN_THUMB_W {
        2
    } else {
        1
    };
    let thumb_w = thumb_for(flow_cols).max(160.);
    let template_cols = if viewport_width >= 1080. {
        4
    } else if viewport_width >= 640. {
        2
    } else {
        1
    };
    ListLayout { flow_cols, thumb_w, template_cols }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn flows_grid_adapts_columns_and_thumbnail_width_to_viewport() {
        let wide = list_layout(1512.);
        assert_eq!(wide.flow_cols, 3);
        assert_eq!(wide.template_cols, 4);
        assert!(wide.thumb_w >= 430.);

        let laptop = list_layout(1140.);
        assert_eq!(laptop.flow_cols, 3);
        assert!(laptop.thumb_w >= MIN_THUMB_W && laptop.thumb_w < 418.);

        let medium = list_layout(960.);
        assert_eq!(medium.flow_cols, 2);
        assert_eq!(medium.template_cols, 2);
        assert!(medium.thumb_w >= MIN_THUMB_W);

        let narrow = list_layout(600.);
        assert_eq!(narrow.flow_cols, 1);
        assert_eq!(narrow.template_cols, 1);
    }

    #[test]
    fn rendered_flow_card_thumbnails_never_overflow_or_overlap_adjacent_cards() {
        struct Probe {
            flows: Vec<dove_flow::Flow>,
            cards: Vec<Rc<Cell<Bounds<Pixels>>>>,
            thumbs: Vec<Rc<Cell<Bounds<Pixels>>>>,
        }

        impl Render for Probe {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let layout = list_layout(f32::from(window.viewport_size().width));
                let models = data::Models::default();
                let record =
                    |cell: Rc<Cell<Bounds<Pixels>>>| canvas(move |bounds, _, _| cell.set(bounds), |_, _, _, _| {}).absolute().inset_0();
                let cards = self.flows.iter().enumerate().map(|(ix, flow)| {
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .gap(px(10.))
                        .py(px(14.))
                        .px(px(16.))
                        .border_1()
                        .child(record(self.cards[ix].clone()))
                        .child(
                            div().flex().w_full().h(px(108.)).overflow_hidden().child(
                                div()
                                    .relative()
                                    .flex_none()
                                    .child(thumb::thumbnail(flow, layout.thumb_w, 108., &models, &BTreeMap::new(), true, cx))
                                    .child(record(self.thumbs[ix].clone())),
                            ),
                        )
                });
                div().size_full().px(px(BODY_PAD_X)).py(px(22.)).child(
                    div().grid().grid_cols(layout.flow_cols).items_stretch().gap_x(px(CARD_GAP_X)).gap_y(px(10.)).w_full().children(cards),
                )
            }
        }

        let default_team = dove_flow::default_flow(&dove_flow::default::bundled(), false);
        let mut flock = default_team.clone();
        for node in &mut flock.graph.nodes {
            if let dove_flow::model::NodeKind::Agent(agent) = &mut node.kind {
                agent.limits.copies = 32;
            }
        }
        let flows = vec![default_team, flock];

        for width in [1512., 1200., 1100., 900., 600.] {
            let cx = gpui_test::TestAppContext::single();
            let cards: Vec<_> = (0..flows.len()).map(|_| Rc::new(Cell::new(Bounds::default()))).collect();
            let thumbs: Vec<_> = (0..flows.len()).map(|_| Rc::new(Cell::new(Bounds::default()))).collect();
            let (probe_flows, probe_cards, probe_thumbs) = (flows.clone(), cards.clone(), thumbs.clone());
            let window = cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::init(crate::theme::ThemeKey::dark(), cx);
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(width), px(720.))))),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| Probe { flows: probe_flows, cards: probe_cards, thumbs: probe_thumbs }),
                )
                .expect("test window opens")
            });
            cx.update(|cx| {
                AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                    })
                    .expect("window draws");
            });

            for ix in 0..flows.len() {
                let card = cards[ix].get();
                let thumb = thumbs[ix].get();
                assert!(
                    f32::from(card.origin.x + card.size.width) <= width - BODY_PAD_X + 1.,
                    "width={width} card={ix}: card overflows viewport ({card:?})"
                );
                assert!(
                    f32::from(thumb.origin.x + thumb.size.width) <= f32::from(card.origin.x + card.size.width) - 15.,
                    "width={width} card={ix}: thumbnail overflows card ({thumb:?} vs {card:?})"
                );
            }
            let c0 = cards[0].get();
            let c1 = cards[1].get();
            if (f32::from(c0.origin.y) - f32::from(c1.origin.y)).abs() < 1. {
                assert!(
                    f32::from(c0.origin.x + c0.size.width) <= f32::from(c1.origin.x) + 0.5,
                    "width={width}: adjacent cards overlap ({c0:?} vs {c1:?})"
                );
            }
        }
    }
}
