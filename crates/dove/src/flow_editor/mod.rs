//! The flow editor (135464, 137464, 138643, 141904; sheet 139811): the
//! Agents view's page for one flow, between the top bar and the status bar.
//!
//! - The flow header (52px): ‹ Flows (‹ Flow inside a team), the flow's
//!   tile, name and summary (inside a team the crumb), Edit | Runs |
//!   Versions, what's going on ("Saved · applies to new runs", "1 change to
//!   keep", "Trying with a sample request", a problem), Share (or Save flow
//!   while it isn't saved yet), what a run costs about, "Starts from …" and
//!   Try it (Stop while it runs).
//! - Edit: the left panel's tabs (Build with AI | Nodes | Flow; while
//!   trying, the try), the canvas, and the right panel (the selection's
//!   details; while trying, the selected node's part of the run).
//! - Runs and Versions: the flow's runs (`crate::flow_runs`) and versions
//!   (`crate::pages::flows::versions`) under the same header.
//!
//! The canvas's menus and popovers live here: the node menu, "Add a node",
//! a loop's limit, "can ask", a problem's Fix, a comment's title, the
//! model picker.

mod ai;
pub mod canvas;
pub mod doc;
pub mod edit;
mod flow_tab;
pub mod geometry;
pub mod inspector;
mod left_width;
pub mod models;
pub mod node_card;
pub mod paint;
pub mod palette;
pub mod preview;
mod report_sheet;
pub mod run_view;
mod teams;
mod tools_sheet;
mod trying;
mod ui;

use std::{collections::BTreeSet, path::PathBuf, rc::Rc, sync::Arc};

use dove_flow::{
    model::{AfterLimit, Flow, FlowId, NodeId, NodeKind, PortRef, Wire, WireId, WireKind},
    store::FlowStore,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::{
    ai::{AiEvent, AiPanel},
    canvas::{CanvasEvent, FlowCanvas},
    doc::{DocEvent, FlowDoc, Outside, Place, SaveState, Selection},
    flow_tab::FlowTab,
    inspector::{Inspector, InspectorEvent},
    left_width::LeftWidth,
    palette::{Existing, NodeSearch, Palette, PaletteEvent, Pick, SearchEvent},
    trying::{Trying, TryingEvent},
    ui::{HEADER_H, TABS_H},
};
use crate::{
    agents::AgentStore,
    ai::picker,
    flow_runs::RunsView,
    flow_triggers::FlowLibrary,
    kit::{Menu, MenuEvent, MenuItem, menu_overlay},
    pages::flows::{data::FlowRef, share, versions::VersionsView},
    theme::{Tokens, tokens, with_alpha},
};

#[derive(Clone, Debug)]
pub enum FlowEditorEvent {
    /// Closed (‹ Flows, or another page took the view).
    Closed {
        back_to_settings: bool,
    },
    /// "Connect DeepSeek…", "Add MCP server": Settings › AI or › Tools.
    OpenProviders,
    OpenMcpSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    Ai,
    Nodes,
    Flow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Edit,
    Runs,
    Versions,
}

/// The editor drawn last: the one a panel's menu opens in.
struct Current(WeakEntity<FlowEditor>);

impl Global for Current {}

/// Open `items` as a menu at `at` over the flow editor (the details'
/// selects use it).
pub(crate) fn open_menu(items: Vec<MenuItem>, at: Point<Pixels>, width: f32, window: &mut Window, cx: &mut App) {
    let Some(editor) = cx.try_global::<Current>().and_then(|current| current.0.upgrade()) else { return };
    editor.update(cx, |editor, cx| editor.show_menu(items, at, width, window, cx));
}

/// Whether a flow-editor dropdown menu overlay is currently open.
pub(crate) fn menu_open(cx: &App) -> bool {
    cx.try_global::<Current>().and_then(|current| current.0.upgrade()).is_some_and(|editor| editor.read(cx).menu.is_some())
}

/// Reveal `target` in the active flow editor: switches to the Flow tab for
/// flow-level targets, or selects and centers the target node/wire.
pub(crate) fn reveal_target(target: dove_flow::Target, cx: &mut App) {
    let Some(editor) = cx.try_global::<Current>().and_then(|current| current.0.upgrade()) else { return };
    editor.update(cx, |editor, cx| editor.reveal_target(target, cx));
}

/// What's open while editing.
struct Session {
    doc: Entity<FlowDoc>,
    canvas: Entity<FlowCanvas>,
    inspector: Entity<Inspector>,
    ai: Entity<AiPanel>,
    flow_tab: Entity<FlowTab>,
    trying: Option<Entity<Trying>>,
    runs: Option<Entity<RunsView>>,
    versions: Option<Entity<VersionsView>>,
    _subscriptions: Vec<Subscription>,
    /// Looks for changes made to the flow's file outside the editor.
    _watch: Task<()>,
}

struct SearchOpen {
    popover: Entity<NodeSearch>,
    world: geometry::Pos,
    from: Option<PortRef>,
    _subscription: Subscription,
}

/// A popover over the canvas.
enum Popover {
    /// A loop's limit, or "can ask" (with its "What for").
    Wire { wire: WireId, at: Point<Pixels>, purpose: Entity<TextareaState>, _subscription: Subscription },
    /// A comment's title.
    Comment { at: Point<Pixels>, title: Entity<InputState>, _subscription: Subscription },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RenameTarget {
    Flow,
    Swarm(dove_flow::model::SwarmId),
}

struct TitleRename {
    target: RenameTarget,
    original: String,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct FlowEditor {
    open: bool,
    focus_handle: FocusHandle,
    restore_focus: Option<FocusHandle>,
    session: Option<Session>,
    palette: Entity<Palette>,
    left: Left,
    left_width: LeftWidth,
    /// A narrow window: the left panel open as a drawer over the canvas.
    drawer: Option<Left>,
    /// An unsaved copy of a template ("Change it first"): ‹ Templates and Discard.
    template: Option<String>,
    /// A flow opened from a run after it was deleted (`Some(from the
    /// project)`): not saved, Restore flow brings it back where it was.
    deleted: Option<bool>,
    mode: Mode,
    search: Option<SearchOpen>,
    menu: Option<(Entity<Menu>, Subscription)>,
    popover: Option<Popover>,
    title_rename: Option<TitleRename>,
    notice: Option<SharedString>,
    notice_task: Option<Task<()>>,
    /// The project it was opened from (its MCP servers, Save flow's place).
    cwd: Option<PathBuf>,
    /// What the environment check last looked at.
    env_signature: Option<String>,
    env_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FlowEditorEvent> for FlowEditor {}

impl Focusable for FlowEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A notice shows this long.
const NOTICE_FOR: std::time::Duration = std::time::Duration::from_secs(4);
/// How often the flow's file is looked at for changes made outside the editor.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// "Starts from …": the trigger kinds, as the header and the Flow tab say them.
pub(crate) const STARTS: [(&str, &str, &str); 7] = [
    ("onTask", "Starts from a task", "A task you give it"),
    ("onPrComment", "Starts from a PR comment", "A comment on a PR"),
    ("onFileSave", "Starts from a file save", "A saved file"),
    ("onSchedule", "Starts from a schedule", "A schedule"),
    ("onMerge", "Starts from a merge", "A merge"),
    ("onIssue", "Starts from an issue", "An issue"),
    ("onPullRequest", "Starts from a pull request", "A pull request opening"),
];

/// Which of [`STARTS`] `kind` is.
pub(crate) fn start_index(kind: &NodeKind) -> Option<usize> {
    Some(match kind {
        NodeKind::OnPrompt => 0,
        NodeKind::OnPrComment { .. } => 1,
        NodeKind::OnFileSave { .. } => 2,
        NodeKind::OnSchedule { .. } => 3,
        NodeKind::OnMerge { .. } => 4,
        NodeKind::OnIssue { .. } => 5,
        NodeKind::OnPullRequest { .. } => 6,
        _ => return None,
    })
}

/// A new trigger of [`STARTS`] `ix`.
pub(crate) fn start_kind(ix: usize) -> NodeKind {
    match ix {
        4 => NodeKind::OnMerge { branch: None },
        5 => NodeKind::OnIssue { label: None },
        6 => NodeKind::OnPullRequest { branch: None },
        ix => palette::new_kind(STARTS[ix.min(3)].0).unwrap_or(NodeKind::OnPrompt),
    }
}

/// Where the flow `doc` is saved, as the Flows page names it.
pub(super) fn flow_ref(doc: &FlowDoc) -> Option<FlowRef> {
    match doc.place()? {
        Place::User(_) => Some(FlowRef::User(doc.flow().id.clone())),
        Place::Project(path) => Some(FlowRef::Project(path.clone())),
    }
}

impl FlowEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let palette = cx.new(|cx| Palette::new(window, cx));
        let mut subscriptions = vec![cx.subscribe_in(&palette, window, |this, _, event: &PaletteEvent, window, cx| match event {
            PaletteEvent::Add(id) => this.add_at_center(id, window, cx),
            PaletteEvent::AddTeam(name) => {
                let kind = NodeKind::Swarm { swarm: dove_flow::model::SwarmId::new(format!("saved:{name}")) };
                this.add_kind_at_center(kind, window, cx);
            }
        })];
        subscriptions.push(cx.on_app_quit(|this, cx| {
            this.quitting(cx);
            async {}
        }));
        cx.set_global(Current(cx.entity().downgrade()));
        FlowEditor {
            open: false,
            focus_handle: cx.focus_handle(),
            restore_focus: None,
            session: None,
            palette,
            left: Left::Nodes,
            left_width: LeftWidth::load(),
            drawer: None,
            template: None,
            deleted: None,
            mode: Mode::Edit,
            search: None,
            menu: None,
            popover: None,
            title_rename: None,
            notice: None,
            notice_task: None,
            cwd: None,
            env_signature: None,
            env_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.open
    }

    /// Open on `flow` saved at `place` (`None`: not saved yet, until Save
    /// flow), asking first about what the open flow has not kept
    /// ([`Self::leave_then`]).
    pub fn open_at(
        &mut self,
        flow: Flow,
        place: Option<Place>,
        template: Option<String>,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open
            && crate::flow_runs::runs_view::wants_runs(&flow.id, cx)
            && self.session.as_ref().is_some_and(|session| session.doc.read(cx).flow().id == flow.id)
        {
            self.set_mode(Mode::Runs, window, cx);
            window.dispatch_action(Box::new(crate::actions::ShowAgentsView), cx);
            cx.notify();
            return;
        }
        self.leave_then(window, cx, move |this, window, cx| this.open_now(flow, place, template, cwd, window, cx));
    }

    /// [`Self::open_at`] without asking. A flow not saved yet gets its id
    /// now, so its Try it runs are kept under it and still open it after
    /// Save flow.
    fn open_now(
        &mut self,
        mut flow: Flow,
        place: Option<Place>,
        template: Option<String>,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if place.is_none() && flow.id.as_str().is_empty() {
            flow.id = dove_flow::store::new_id();
        }
        self.template = template.filter(|name| !name.is_empty() && place.is_none());
        self.deleted = None;
        if !self.open {
            self.restore_focus = window.focused(cx);
        }
        self.flush(cx);
        // Keys connected since the last open show as connected.
        models::refresh();
        let flow_id = flow.id.clone();
        let doc = cx.new(|_| FlowDoc::new(flow, place));
        let canvas = cx.new(|cx| FlowCanvas::new(doc.clone(), cx));
        let inspector = cx.new(|cx| Inspector::new(doc.clone(), cx));
        let ai = cx.new(|cx| AiPanel::new(doc.clone(), cwd.clone(), window, cx));
        let flow_tab = cx.new(|cx| FlowTab::new(doc.clone(), cwd.clone(), window, cx));
        let mut subscriptions = vec![
            cx.subscribe_in(&canvas, window, |this, _, event: &CanvasEvent, window, cx| this.canvas_event(event, window, cx)),
            cx.subscribe_in(&inspector, window, |this, _, event: &InspectorEvent, window, cx| match event {
                InspectorEvent::PickModel { node, anchor } => this.pick_model(node.clone(), format!("{MODEL_KEY}-{}", node.as_str()), Some(*anchor), window, cx),
                InspectorEvent::Tools { node, at } => this.tools_menu(node.clone(), *at, window, cx),
                InspectorEvent::AddInput { node, at } => this.inputs_menu(node.clone(), *at, window, cx),
                InspectorEvent::AddAsk { node, at } => this.ask_menu(node.clone(), *at, window, cx),
                InspectorEvent::AddTalk { node, at } => this.talk_menu(node.clone(), *at, window, cx),
                InspectorEvent::EditWire { wire, at } => this.open_wire(wire.clone(), *at, window, cx),
                InspectorEvent::OpenMcpSettings => cx.emit(FlowEditorEvent::OpenMcpSettings),
                InspectorEvent::Notice(text) => this.show_notice(text.clone(), cx),
            }),
            cx.subscribe(&ai, |this, _, event: &AiEvent, cx| match event {
                AiEvent::Notice(text) => this.show_notice(text.clone(), cx),
                AiEvent::SaveFlow => {
                    this.save_flow(cx);
                }
            }),
            cx.subscribe(&doc, |this, doc, event: &DocEvent, cx| {
                if matches!(event, DocEvent::Saved) && *doc.read(cx).save_state() == SaveState::Saved {
                    FlowLibrary::refresh_global(cx);
                    if let Some(versions) = this.session.as_ref().and_then(|session| session.versions.clone()) {
                        versions.update(cx, |versions, cx| versions.refresh(cx));
                    }
                }
                if matches!(event, DocEvent::ScopeChanged) {
                    this.title_rename = None;
                }
                if matches!(event, DocEvent::Changed) {
                    this.check_environment(cx);
                }
                if let DocEvent::Outside(outside) = event {
                    let text = match outside {
                        Outside::Reloaded => "The flow changed on disk (a restore, a pull or a run's save). This is it now.",
                        Outside::Merged => "The flow changed on disk. Your unsaved edits are kept on top of that change.",
                        Outside::Stuck => "The flow changed on disk where you edited it too. Saving stopped so your edits don't overwrite it: reopen the flow to see that version.",
                    };
                    this.show_notice(text.into(), cx);
                }
                cx.notify();
            }),
        ];
        if let Some(library) = FlowLibrary::global(cx) {
            subscriptions.push(cx.observe(&library, |_, _, cx| cx.notify()));
        }
        let focus = canvas.read(cx).focus_handle(cx);
        // The flow's file, every few seconds: a Restore, a pull or a run's
        // "Save to the flow" shows here before an edit would write over it.
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                if this.update(cx, |this, cx| this.check_disk(cx)).is_err() {
                    break;
                }
            }
        });
        self.session = Some(Session {
            doc,
            canvas,
            inspector,
            ai,
            flow_tab,
            trying: None,
            runs: None,
            versions: None,
            _subscriptions: subscriptions,
            _watch: watch,
        });
        self.cwd = cwd;
        self.env_signature = None;
        self.check_environment(cx);
        self.left = Left::Nodes;
        self.left_width = LeftWidth::load();
        self.drawer = None;
        self.mode = Mode::Edit;
        self.search = None;
        self.menu = None;
        close_picker(cx);
        self.popover = None;
        self.title_rename = None;
        self.notice = None;
        self.open = true;
        if crate::flow_runs::runs_view::wants_runs(&flow_id, cx) {
            self.set_mode(Mode::Runs, window, cx);
        }
        window.dispatch_action(Box::new(crate::actions::ShowAgentsView), cx);
        // After the action, which runs deferred: switching to the view focuses
        // its page, and the canvas's keys (Space) would do nothing until a click.
        // On the Runs tab this canvas isn't drawn.
        if self.mode == Mode::Edit {
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        cx.notify();
    }

    /// Open on `flow` saved in your flows (`store`; `None`: not saved yet).
    pub fn open(&mut self, flow: Flow, store: Option<Arc<FlowStore>>, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_at(flow, store.map(Place::User), None, cwd, window, cx);
    }

    /// Open on the flow a run ran, not saved (Open flow ↗ of a run whose
    /// flow was never saved, or was deleted since: `deleted` says whether
    /// from the project). Save flow keeps its id, so the run is its own.
    pub fn open_ran(&mut self, flow: Flow, deleted: Option<bool>, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_then(window, cx, move |this, window, cx| {
            let name = flow.name.clone();
            this.open_now(flow, None, None, cwd, window, cx);
            this.deleted = deleted;
            if deleted.is_some() {
                this.show_notice(
                    format!("“{name}” was deleted. This is the flow as the run ran it: Restore flow brings it back.").into(),
                    cx,
                );
            }
        });
    }

    /// When the editor is open on the flow `id`, not saved yet, show it as it
    /// is (its Runs tab when a run of it was asked for) and say so.
    pub fn reveal_unsaved(&mut self, id: &FlowId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.open {
            return false;
        }
        let Some(session) =
            self.session.as_mut().filter(|session| session.doc.read(cx).place().is_none() && session.doc.read(cx).flow().id == *id)
        else {
            return false;
        };
        if crate::flow_runs::runs_view::wants_runs(id, cx) {
            session.runs = None;
            self.set_mode(Mode::Runs, window, cx);
        }
        window.dispatch_action(Box::new(crate::actions::ShowAgentsView), cx);
        true
    }

    /// A new flow from a description (the Flows page's "Describe a flow…"):
    /// a starting flow, and Build with AI asked to make what it says.
    pub fn build_with_ai(&mut self, prompt: String, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let mut flow = dove_flow::templates::template("blank").unwrap_or_else(|| dove_flow::default_flow(&[], false));
        flow.id = dove_flow::store::new_id();
        flow.name = flow_name_from_prompt(&prompt);
        flow.summary = prompt.clone();
        self.leave_then(window, cx, move |this, window, cx| {
            this.open_now(flow, None, None, cwd, window, cx);
            this.left = Left::Ai;
            if let Some(session) = &this.session {
                session.ai.update(cx, |ai, cx| ai.ask(prompt, cx));
            }
        });
    }

    /// Leave the open flow, then `then`. What leaving would lose (Build with
    /// AI's change not kept, a flow not saved yet, a try's changes still in
    /// its copy) is asked about first: Keep keeps it, Discard drops it,
    /// Cancel stays.
    fn leave_then(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let unkept = self.unkept(cx);
        if unkept.is_empty() {
            then(self, window, cx);
            return;
        }
        let answer = crate::chrome::confirm::Confirm::new("Keep your changes to this flow?")
            .detail(unkept.join("\n"))
            .choice("Keep")
            .danger("Discard")
            .cancel("Cancel")
            .default_choice(0)
            .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            match answer.await {
                Some(0) => {
                    // The try's changes first: applying them can fail, and
                    // then nothing is left.
                    let keep = this.update(cx, |this, cx| {
                        this.session.as_ref().and_then(|session| session.trying.clone()).and_then(|trying| trying.read(cx).keep_task(cx))
                    });
                    if let Ok(Some(keep)) = keep {
                        let kept = keep.await;
                        let _ = this.update(cx, |this, cx| match kept {
                            Ok(()) => {
                                if let Some(trying) = this.session.as_ref().and_then(|session| session.trying.clone()) {
                                    trying.update(cx, |trying, _| trying.kept());
                                }
                            }
                            Err(err) => this.show_notice(format!("The try's changes couldn't be applied: {err}").into(), cx),
                        });
                        if this
                            .update(cx, |this, cx| {
                                this.session
                                    .as_ref()
                                    .and_then(|session| session.trying.as_ref())
                                    .is_some_and(|trying| trying.read(cx).unkept().is_some())
                            })
                            .unwrap_or(true)
                        {
                            return;
                        }
                    }
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.keep_flow(cx) {
                            then(this, window, cx);
                        }
                    });
                }
                Some(1) => {
                    let _ = this.update_in(cx, |this, window, cx| then(this, window, cx));
                }
                _ => {}
            }
        })
        .detach();
    }

    /// What leaving the open flow would lose, a line each.
    fn unkept(&self, cx: &App) -> Vec<String> {
        let Some(session) = self.session.as_ref().filter(|_| self.open) else { return Vec::new() };
        let doc = session.doc.read(cx);
        let mut lines = Vec::new();
        if doc.ai().is_some() {
            lines.push("Build with AI's change isn't kept yet.".to_owned());
        }
        if doc.place().is_none() && *doc.save_state() != SaveState::Saved {
            lines.push("The flow isn't saved yet.".to_owned());
        }
        match session.trying.as_ref().and_then(|trying| trying.read(cx).unkept()) {
            Some(1) => lines.push("Its try changed 1 file in its copy: Keep puts it in your project.".to_owned()),
            Some(files) => lines.push(format!("Its try changed {files} files in its copy: Keep puts them in your project.")),
            None => {}
        }
        lines
    }

    /// Keep Build with AI's change and save a flow not saved yet; `false`
    /// when it couldn't be saved (a notice says why).
    fn keep_flow(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(doc) = self.session.as_ref().map(|session| session.doc.clone()) else { return true };
        if let Some(Err(err)) = doc.update(cx, |doc, cx| doc.keep_ai(cx)) {
            self.show_notice(format!("The flow couldn't be saved: {err}").into(), cx);
            return false;
        }
        let saved = doc.read(cx).place().is_some() || *doc.read(cx).save_state() == SaveState::Saved;
        saved || self.save_flow(cx)
    }

    /// dove quits: nothing can be asked now, so what's pending is saved,
    /// Build with AI's change kept with it.
    fn quitting(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.session.as_ref().map(|session| session.doc.clone()) else { return };
        let saved = doc.update(cx, |doc, cx| if doc.place().is_some() { doc.keep_ai(cx) } else { None });
        if let Some(Err(err)) = saved {
            log::warn!("saving the flow: {err}");
        }
        self.flush(cx);
    }

    /// Leave the editor: save what's pending, hand focus back.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.flush(cx);
        if let Some(trying) = self.session.as_ref().and_then(|session| session.trying.clone()) {
            trying.update(cx, |trying, cx| trying.stop(cx));
        }
        if let Some(flow_id) = self.session.as_ref().map(|session| session.doc.read(cx).flow().id.clone()) {
            crate::flow_runs::runs_view::clear_request(&flow_id, cx);
        }
        self.open = false;
        self.session = None;
        self.search = None;
        self.menu = None;
        close_picker(cx);
        self.popover = None;
        self.title_rename = None;
        if let Some(previous) = self.restore_focus.take() {
            previous.focus(window, cx);
        }
        FlowLibrary::refresh_global(cx);
        cx.emit(FlowEditorEvent::Closed { back_to_settings: false });
        cx.notify();
    }

    /// ‹ Flows: back to the Flows page.
    fn back_to_flows(&mut self, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ask {
            self.leave_then(window, cx, |this, window, cx| this.back_to_flows(false, window, cx));
            return;
        }
        let templates = self.is_template_copy(cx);
        self.close(window, cx);
        if templates {
            crate::pages::flows::open_templates(window, cx);
        } else {
            crate::pages::flows::open(window, cx);
        }
    }

    /// Whether the open flow is a template's copy not saved yet.
    fn is_template_copy(&self, cx: &App) -> bool {
        self.template.is_some() && self.session.as_ref().is_some_and(|session| session.doc.read(cx).place().is_none())
    }

    /// Reopen after Share moved the flow between your flows and the project's.
    fn reopen(&mut self, at: FlowRef, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        match at {
            FlowRef::Project(path) => match dove_flow::project::read(&path) {
                Ok(flow) => self.open_now(flow, Some(Place::Project(path)), None, cwd, window, cx),
                Err(err) => self.show_notice(format!("The flow can't open: {err}").into(), cx),
            },
            FlowRef::User(id) => {
                let Some(dir) = dove_agents::native::agent_dir() else { return };
                let store = Arc::new(FlowStore::open(&dir));
                match store.load(&id) {
                    Ok(flow) => self.open_now(flow, Some(Place::User(store)), None, cwd, window, cx),
                    Err(err) => self.show_notice(format!("The flow can't open: {err}").into(), cx),
                }
            }
            FlowRef::Builtin => {}
        }
    }

    fn check_environment(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let flow = session.doc.read(cx).flow().clone();
        let signature = environment_signature(&flow);
        if self.env_signature.as_ref() == Some(&signature) {
            return;
        }
        self.env_signature = Some(signature);
        let Some(cwd) = self.cwd.clone().or_else(dove_agents::native::agent_dir) else { return };
        let doc = session.doc.downgrade();
        let work = cx.background_executor().spawn(async move { dove_agents::native::check_flow(&flow, &cwd) });
        self.env_task = Some(cx.spawn(async move |_, cx| match work.await {
            Ok(problems) => {
                let _ = doc.update(cx, |doc, cx| doc.set_env_problems(problems, cx));
            }
            Err(err) => log::warn!("checking the flow's models and MCP servers: {err:#}"),
        }));
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        if let Some(Err(err)) = session.doc.update(cx, |doc, cx| doc.flush(cx)) {
            log::warn!("saving the flow: {err}");
        }
    }

    /// Whether the flow's file changed outside the editor (a Restore, a
    /// pull, a run's "Save to the flow"); the flow takes it in.
    fn check_disk(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.session.as_ref().map(|session| session.doc.clone()) else { return };
        let Some((file, generation)) = doc.read(cx).watch() else { return };
        let read = cx.background_executor().spawn(async move { std::fs::read_to_string(file).ok() });
        cx.spawn(async move |_, cx| {
            let text = read.await;
            doc.update(cx, |doc, cx| doc.disk_read(generation, text, cx));
        })
        .detach();
    }

    fn show_notice(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.notice = Some(text);
        self.notice_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        // Back from Versions after a Restore: the flow shows it now.
        if mode == Mode::Edit {
            self.check_disk(cx);
        }
        let Some(session) = &mut self.session else { return };
        let doc = session.doc.read(cx);
        let id = doc.flow().id.clone();
        let at = flow_ref(doc);
        if mode == Mode::Edit {
            crate::flow_runs::runs_view::clear_request(&id, cx);
        }
        match mode {
            Mode::Runs if session.runs.is_none() => session.runs = Some(cx.new(|cx| RunsView::new(id, window, cx))),
            Mode::Versions if session.versions.is_none() => {
                if let Some(at) = at {
                    session.versions = Some(cx.new(|cx| VersionsView::new(at, window, cx)));
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Versions, for "See what changed" on a flow someone else changed.
    pub fn show_versions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(Mode::Versions, window, cx);
    }

    /// Save immediately (the action pill's Save or Ctrl+S): keeps pending
    /// Build with AI changes, adopts an unsaved flow, or flushes pending edits
    /// to disk without waiting for the autosave debounce.
    fn save_now(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let has_ai = session.doc.read(cx).ai().is_some();
        let unsaved_flow = session.doc.read(cx).place().is_none();
        if has_ai {
            let saved = session.doc.update(cx, |doc, cx| doc.keep_ai(cx));
            if !unsaved_flow {
                match saved {
                    Some(Ok(())) => FlowLibrary::refresh_global(cx),
                    Some(Err(err)) => self.show_notice(format!("The flow couldn't be saved: {err}").into(), cx),
                    None => {}
                }
                cx.notify();
                return;
            }
        }
        if unsaved_flow {
            self.save_flow(cx);
        } else {
            let result = session.doc.update(cx, |doc, cx| doc.flush(cx));
            match result {
                Some(Ok(())) => FlowLibrary::refresh_global(cx),
                Some(Err(err)) => self.show_notice(format!("The flow couldn't be saved: {err}").into(), cx),
                None => {
                    if let SaveState::Failed(err) = session.doc.read(cx).save_state().clone() {
                        self.show_notice(format!("The flow couldn't be saved: {err}").into(), cx);
                    }
                }
            }
            cx.notify();
        }
    }

    /// Save flow: a flow that isn't saved yet goes to the project's
    /// `.dove/flows` (or your flows without a project) under the id it ran
    /// under, and saves from now on; a deleted one goes back where it was.
    fn save_flow(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else { return false };
        let flow = session.doc.read(cx).flow().clone();
        let project = if self.deleted == Some(false) { None } else { self.cwd.clone() };
        let result = match project {
            Some(root) => dove_flow::project::adopt(&root, &flow)
                .and_then(|path| session.doc.update(cx, |doc, cx| doc.set_place(Place::Project(path), cx))),
            None => match dove_agents::native::agent_dir() {
                Some(dir) => {
                    let store = Arc::new(FlowStore::open(&dir));
                    store.save_new(flow).and_then(|saved| {
                        session.doc.update(cx, |doc, cx| {
                            doc.set_id(saved.id.clone());
                            doc.set_place(Place::User(store), cx)
                        })
                    })
                }
                None => Err(std::io::Error::other("no configuration folder")),
            },
        };
        if result.is_ok() {
            self.deleted = None;
        }
        let saved = result.is_ok();
        match result {
            Ok(()) => FlowLibrary::refresh_global(cx),
            Err(err) => self.show_notice(format!("The flow couldn't be saved: {err}").into(), cx),
        }
        cx.notify();
        saved
    }

    /// Starts from …: the top level's trigger becomes `ix`'s kind.
    fn set_start(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        session.doc.update(cx, |doc, cx| {
            if !doc.scope().is_empty() {
                doc.leave_to(0, cx);
            }
            let kind = start_kind(ix);
            match doc.graph().nodes.iter().find(|node| node.kind.is_trigger()).map(|node| (node.id.clone(), start_index(&node.kind))) {
                // The start it has already keeps its pattern, schedule or branch.
                Some((_, now)) if now == Some(ix) => {}
                Some((id, _)) => doc.update_whole(&id, None, |node| node.kind = kind, cx),
                None => {
                    let left = doc.graph().nodes.iter().map(|node| node.at[0]).fold(f32::MAX, f32::min);
                    let top = doc.graph().nodes.iter().map(|node| node.at[1]).fold(f32::MAX, f32::min);
                    let at = if left == f32::MAX { [0., 0.] } else { [left - 200., top] };
                    doc.add_node(kind, geometry::snap(at), Vec::new(), cx);
                }
            }
        });
    }

    /// Select what the first error points at (its team entered) and scroll it into view.
    fn reveal_problem(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let target = session
            .doc
            .read(cx)
            .problems()
            .find(|problem| problem.severity == dove_flow::Severity::Error)
            .and_then(|problem| problem.at.first().cloned());
        if let Some(target) = target {
            self.reveal_target(target, cx);
        }
    }

    fn reveal_target(&mut self, target: dove_flow::Target, cx: &mut Context<Self>) {
        if matches!(target, dove_flow::Target::Flow) {
            self.left = Left::Flow;
            cx.notify();
            return;
        }
        let Some(session) = &self.session else { return };
        if !session.doc.update(cx, |doc, cx| doc.reveal(&target, cx)) {
            return;
        }
        if let dove_flow::Target::Node { node, .. } = &target {
            let canvas = session.canvas.clone();
            let node = node.clone();
            // After the canvas has laid out the entered scope.
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    if let Some(rect) = canvas.node_rect(&node) {
                        canvas.center_on(rect, cx);
                    }
                })
            });
        }
    }

    fn try_it(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.as_ref().is_some_and(|session| session.doc.read(cx).error_count() > 0) {
            self.reveal_problem(cx);
            self.show_notice("Fix the flow's problem first: Try it is off until it's fixed.".into(), cx);
            return;
        }
        let Some(session) = &mut self.session else { return };
        let trying = match &session.trying {
            Some(trying) => trying.clone(),
            None => {
                let trying = cx.new(|cx| Trying::new(session.doc.clone(), session.canvas.clone(), self.cwd.clone(), window, cx));
                session._subscriptions.push(cx.subscribe_in(&trying, window, |this, _, event: &TryingEvent, window, cx| match event {
                    TryingEvent::Close => {
                        if let Some(session) = &mut this.session {
                            session.trying = None;
                            session.canvas.update(cx, |canvas, cx| canvas.clear_run(cx));
                        }
                        cx.notify();
                    }
                    TryingEvent::Earlier => this.set_mode(Mode::Runs, window, cx),
                    TryingEvent::Notice(text) => this.show_notice(text.clone(), cx),
                }));
                session.trying = Some(trying.clone());
                trying
            }
        };
        trying.update(cx, |trying, cx| trying.start(window, cx));
        cx.notify();
    }

    // Adding nodes.

    fn add_at_center(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let kind = match id {
            "team" => NodeKind::Swarm { swarm: dove_flow::model::SwarmId::new("") },
            id => match palette::new_kind(id) {
                Some(kind) => kind,
                None => return,
            },
        };
        self.add_kind_at_center(kind, window, cx);
    }

    fn add_kind_at_center(&mut self, kind: NodeKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let center = session.canvas.read(cx).center_world();
        let at = geometry::snap([center[0] - geometry::node_width(&kind, false) / 2., center[1] - geometry::HEAD_H]);
        session.doc.update(cx, |doc, cx| doc.add_node(kind, at, Vec::new(), cx));
        let focus = session.canvas.read(cx).focus_handle(cx);
        focus.focus(window, cx);
    }

    /// "Add a node" at `screen`, from pin `from` when a drag let go or
    /// `connect` (C on a focused pin: the inputs already there that take it).
    fn open_search(
        &mut self,
        screen: Point<Pixels>,
        world: geometry::Pos,
        from: Option<PortRef>,
        connect: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.read(cx);
        let swarms = doc.flow().swarms.clone();
        let from_port = from.as_ref().and_then(|end| {
            let node = doc.node(&end.node)?;
            let port = dove_flow::ports::find(&node.kind, &swarms, &end.port)?;
            let label = if port.label.is_empty() { end.port.to_string() } else { port.label.clone() };
            Some((port, label))
        });
        // Inputs already on the canvas that take what the pin gives.
        let existing: Vec<Existing> = match &from_port {
            Some((port, from_label)) if port.dir == dove_flow::ports::PortDir::Out && port.ty == dove_flow::ports::PortType::Data => doc
                .graph()
                .nodes
                .iter()
                .filter(|node| from.as_ref().is_some_and(|from| from.node != node.id))
                .flat_map(|node| {
                    dove_flow::ports::ports(&node.kind, &swarms)
                        .into_iter()
                        .filter(|input| input.dir == dove_flow::ports::PortDir::In && dove_flow::ports::infer(port, input).is_some())
                        .map(|input| {
                            let report = matches!(node.kind, NodeKind::ReportToYou(_));
                            let title = geometry::node_title(&swarms, node);
                            // An input that takes several wires gets a row named after the pin.
                            let name = if input.multi {
                                from_label.clone()
                            } else {
                                // As the card writes it ("question" for a check's value).
                                Some(geometry::port_label(&node.kind, &input))
                                    .filter(|label| !label.is_empty())
                                    .unwrap_or_else(|| input.id.to_string())
                            };
                            Existing {
                                port: PortRef { node: node.id.clone(), port: input.id.clone() },
                                label: if report { title } else { format!("{title} · {name}") },
                                // What it takes, as the keyboard's "Connect … to" says it.
                                takes: if report {
                                    "in the summary".to_owned()
                                } else {
                                    input.pin.unwrap_or(dove_flow::model::PinType::Text).word().to_owned()
                                },
                                color: geometry::node_color(node),
                                icon: node_card::node_icon(node),
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .collect(),
            _ => Vec::new(),
        };
        let popover = cx.new(|cx| NodeSearch::new(screen, from_port, existing, connect, swarms, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, _, event: &SearchEvent, window, cx| {
            let open = this.search.take();
            if let Some(session) = &this.session {
                session.canvas.update(cx, |canvas, cx| canvas.set_pending(None, cx));
            }
            if let (SearchEvent::Picked(pick), Some(open)) = (event, open) {
                this.picked(pick.clone(), open.world, open.from, window, cx);
            }
            if let Some(session) = &this.session {
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
            cx.notify();
        });
        let pending = from.clone().filter(|_| !connect).map(|from| (from, world));
        if let Some(session) = &self.session {
            session.canvas.update(cx, |canvas, cx| canvas.set_pending(pending, cx));
        }
        self.search = Some(SearchOpen { popover, world, from, _subscription: subscription });
        cx.notify();
    }

    /// A row of "Add a node" picked: a new node wired to the pin the drag
    /// came from, an existing input wired to it, a comment, or paste.
    fn picked(&mut self, pick: Pick, world: geometry::Pos, from: Option<PortRef>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        match pick {
            Pick::Comment => session.canvas.update(cx, |canvas, cx| canvas.comment_around_selection(cx)),
            Pick::Paste => session.canvas.update(cx, |canvas, cx| canvas.paste(window, cx)),
            Pick::Existing(to) => {
                let Some(from) = from else { return };
                let wire = doc.read(cx).node(&from.node).zip(doc.read(cx).node(&to.node)).and_then(|(a, b)| {
                    let swarms = &doc.read(cx).flow().swarms;
                    let out = dove_flow::ports::find(&a.kind, swarms, &from.port)?;
                    let input = dove_flow::ports::find(&b.kind, swarms, &to.port)?;
                    Some(Wire::new(WireId::new(""), dove_flow::ports::infer(&out, &input)?, from.clone(), to.clone()))
                });
                if let Some(wire) = wire {
                    doc.update(cx, |doc, cx| doc.connect(wire, None, cx));
                }
            }
            Pick::New(id) => {
                let kind = match id {
                    "team" => NodeKind::Swarm { swarm: dove_flow::model::SwarmId::new("") },
                    id => match palette::new_kind(id) {
                        Some(kind) => kind,
                        None => return,
                    },
                };
                let wire = from.and_then(|end| {
                    let doc = doc.read(cx);
                    let node = doc.node(&end.node)?;
                    let port = dove_flow::ports::find(&node.kind, &doc.flow().swarms, &end.port)?;
                    let other = palette::compatible_port(&kind, &doc.flow().swarms, &port)?;
                    let blank = PortRef { node: NodeId::new(""), port: other.id.clone() };
                    Some(match port.dir {
                        dove_flow::ports::PortDir::In => Wire::new(WireId::new(""), dove_flow::ports::infer(&other, &port)?, blank, end),
                        _ => Wire::new(WireId::new(""), dove_flow::ports::infer(&port, &other)?, end, blank),
                    })
                });
                let width = geometry::node_width(&kind, !doc.read(cx).scope().is_empty());
                let at = match &wire {
                    Some(wire) if wire.to.node.as_str().is_empty() => [world[0], world[1] - geometry::HEAD_H - 20.],
                    Some(_) => [world[0] - width, world[1] - geometry::HEAD_H - 20.],
                    None => [world[0] - width / 2., world[1] - geometry::HEAD_H / 2.],
                };
                if matches!(kind, NodeKind::Swarm { .. }) {
                    doc.update(cx, |doc, cx| doc.add_node(kind, geometry::snap(at), Vec::new(), cx));
                } else {
                    doc.update(cx, |doc, cx| doc.add_node(kind, geometry::snap(at), wire.into_iter().collect(), cx));
                }
            }
        }
    }

    // The canvas's events.

    fn canvas_event(&mut self, event: &CanvasEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            CanvasEvent::QuickAdd { screen, world, from, connect } => self.open_search(*screen, *world, from.clone(), *connect, window, cx),
            CanvasEvent::Notice(text) => self.show_notice(text.clone(), cx),
            CanvasEvent::Menu { screen, world, node } => match node {
                Some(_) => self.node_menu(*screen, window, cx),
                None => self.open_search(*screen, *world, None, false, window, cx),
            },
            CanvasEvent::Wire { wire, screen } => self.open_wire(wire.clone(), *screen, window, cx),
            CanvasEvent::Model { node } => self.pick_model(node.clone(), card_model_key(node.as_str()), None, window, cx),
            CanvasEvent::Problem { node, screen } => self.problem_menu(node.clone(), *screen, window, cx),
            CanvasEvent::Details { node } => {
                if let Some(session) = &self.session {
                    let node = node.clone();
                    session.doc.update(cx, |doc, cx| doc.select(Selection::node(node), cx));
                    let inspector = session.inspector.clone();
                    cx.defer_in(window, move |_, window, cx| inspector.update(cx, |inspector, cx| inspector.focus_name(window, cx)));
                }
            }
            CanvasEvent::Comment { id, screen } => self.open_comment(id.clone(), *screen, window, cx),
            CanvasEvent::InstallServer => cx.emit(FlowEditorEvent::OpenMcpSettings),
            CanvasEvent::Save => self.save_now(cx),
            // A paused node's Fix ("Paused: Anthropic key not valid"): that node, and where keys are fixed.
            CanvasEvent::Fix(path) => {
                if let Some(session) = &self.session {
                    let node = NodeId::new(path.rsplit('/').next().unwrap_or(path));
                    session.doc.update(cx, |doc, cx| doc.select(Selection::node(node), cx));
                }
                cx.emit(FlowEditorEvent::OpenProviders);
            }
            CanvasEvent::OpenCopy { .. } | CanvasEvent::RunNode { .. } | CanvasEvent::RunWire { .. } | CanvasEvent::UserPanned => {}
        }
    }

    pub(crate) fn show_menu(&mut self, items: Vec<MenuItem>, at: Point<Pixels>, width: f32, window: &mut Window, cx: &mut Context<Self>) {
        let menu = cx.new(|cx| Menu::new(items, at, Anchor::TopLeft, window, cx).width(width));
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                if let Some(session) = &this.session {
                    let focus = session.canvas.read(cx).focus_handle(cx);
                    focus.focus(window, cx);
                }
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    /// Right-click on a node (or on several selected).
    fn node_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let canvas = session.canvas.clone();
        let inspector = session.inspector.clone();
        let ai = session.ai.clone();
        let this = cx.entity().downgrade();
        let selection = doc.read(cx).selection().clone();
        let count = selection.nodes.len();
        let dispatch = |action: Box<dyn Action>| move |window: &mut Window, cx: &mut App| window.dispatch_action(action.boxed_clone(), cx);
        let mut items = Vec::new();
        if count > 1 {
            items.push(
                MenuItem::new("Collapse into a team")
                    .kbd(crate::palette::keys_for(&crate::actions::FlowMakeSwarm, cx).unwrap_or_default())
                    .icon(IconName::Bot)
                    .on_select(dispatch(Box::new(crate::actions::FlowMakeSwarm))),
            );
            {
                let canvas = canvas.clone();
                items.push(
                    MenuItem::new("Add a comment around")
                        .kbd("C")
                        .icon(IconName::FileText)
                        .on_select(move |_, cx| canvas.update(cx, |canvas, cx| canvas.comment_around_selection(cx))),
                );
            }
            items.push(
                MenuItem::new(format!("Duplicate {count} nodes"))
                    .kbd(crate::palette::keys_for(&crate::actions::FlowDuplicate, cx).unwrap_or_default())
                    .icon(IconName::Copy)
                    .on_select(dispatch(Box::new(crate::actions::FlowDuplicate))),
            );
            items.push(MenuItem::separator());
            {
                let (ai, this) = (ai.clone(), this.clone());
                items.push(MenuItem::new("Ask AI about these").ai().on_select(move |window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.left = Left::Ai;
                        cx.notify();
                    });
                    ai.update(cx, |ai, cx| ai.focus_with("", window, cx));
                }));
            }
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new(format!("Delete {count} nodes"))
                    .kbd(crate::palette::keys_for(&crate::actions::FlowDelete, cx).unwrap_or_default())
                    .icon(IconName::Trash)
                    .danger()
                    .on_select(dispatch(Box::new(crate::actions::FlowDelete))),
            );
        } else {
            let Some(node) = selection.single_node().and_then(|id| doc.read(cx).node(id)).cloned() else { return };
            let id = node.id.clone();
            let name = geometry::node_title(&doc.read(cx).flow().swarms, &node);
            {
                let (doc, inspector, id) = (doc.clone(), inspector.clone(), id.clone());
                items.push(MenuItem::new("Rename").kbd("F2").icon(IconName::PencilLine).on_select(move |window, cx| {
                    doc.update(cx, |doc, cx| doc.select(Selection::node(id.clone()), cx));
                    let inspector = inspector.clone();
                    window.defer(cx, move |window, cx| inspector.update(cx, |inspector, cx| inspector.focus_name(window, cx)));
                }));
            }
            if let Some(model) = models::node_model(&node.kind) {
                let current = geometry::strip_effort(model.trim()).to_owned();
                items.push(MenuItem::new("Change model…").logo(models::label(&current).1).on_select(pick_from_menu(
                    this.clone(),
                    id.clone(),
                    at,
                )));
            }
            if matches!(node.kind, NodeKind::Swarm { .. }) {
                let (doc, id) = (doc.clone(), id.clone());
                items.push(MenuItem::new("Open the team").kbd("Enter").icon(IconName::LogIn).on_select(move |_, cx| {
                    doc.update(cx, |doc, cx| {
                        doc.enter(&id, cx);
                    });
                }));
                items.push(
                    MenuItem::new("Take apart")
                        .kbd(crate::palette::keys_for(&crate::actions::FlowUngroup, cx).unwrap_or_default())
                        .on_select(dispatch(Box::new(crate::actions::FlowUngroup))),
                );
            }
            items.push(
                MenuItem::new("Duplicate")
                    .kbd(crate::palette::keys_for(&crate::actions::FlowDuplicate, cx).unwrap_or_default())
                    .icon(IconName::Copy)
                    .on_select(dispatch(Box::new(crate::actions::FlowDuplicate))),
            );
            items.push(
                MenuItem::new("Collapse into a team")
                    .kbd(crate::palette::keys_for(&crate::actions::FlowMakeSwarm, cx).unwrap_or_default())
                    .icon(IconName::Bot)
                    .on_select(dispatch(Box::new(crate::actions::FlowMakeSwarm))),
            );
            {
                let (doc, id) = (doc.clone(), id.clone());
                let off = node.off;
                items.push(
                    MenuItem::new(if off { "Turn on" } else { "Turn off" })
                        .detail(if off { "runs again" } else { "skipped in runs" })
                        .icon(if off { IconName::Power } else { IconName::Minus })
                        .on_select(move |_, cx| doc.update(cx, |doc, cx| doc.update_whole(&id, None, |node| node.off = !off, cx))),
                );
            }
            items.push(MenuItem::separator());
            {
                let (ai, this) = (ai.clone(), this.clone());
                items.push(MenuItem::new("Ask AI to change this node").ai().on_select(move |window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.left = Left::Ai;
                        cx.notify();
                    });
                    ai.update(cx, |ai, cx| ai.focus_with(&format!("Change {name}: "), window, cx));
                }));
            }
            items.push(MenuItem::separator());
            items.push(
                MenuItem::new("Delete")
                    .kbd(crate::palette::keys_for(&crate::actions::FlowDelete, cx).unwrap_or_default())
                    .icon(IconName::Trash)
                    .danger()
                    .on_select(dispatch(Box::new(crate::actions::FlowDelete))),
            );
        }
        self.show_menu(items, at, 260., window, cx);
    }

    /// A node's problem Fix: rename an agent whose name won't do, use the
    /// same model through another provider, connect its provider, pick
    /// another model, or turn the node off.
    fn problem_menu(&mut self, node: NodeId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let Some(found) = doc.read(cx).node(&node).cloned() else { return };
        let this = cx.entity().downgrade();
        let catalog = models::catalog();
        let mut items = Vec::new();
        // Formal safety violations (V01–V04) with deterministic $0 repair (edit mode only).
        if self.mode == Mode::Edit
            && self.deleted.is_none()
            && doc.read(cx).node_problems(&node).iter().any(|problem| problem.code.starts_with('V'))
            && doc.read(cx).can_make_safe()
        {
            let (doc, this) = (doc.clone(), this.clone());
            items.push(
                MenuItem::new("Make safe ($0)")
                    .detail("fixes safety warnings without calling a model")
                    .icon(IconName::ShieldCheck)
                    .on_select(move |_, cx| {
                        let res = doc.update(cx, |doc, cx| doc.make_safe(cx));
                        let msg = match res {
                            Ok(note) => note,
                            Err(err) => err,
                        };
                        let _ = this.update(cx, |editor, cx| editor.show_notice(msg.into(), cx));
                    }),
            );
        }
        // An agent with no name, a taken one or another's (F11).
        if doc.read(cx).node_problems(&node).iter().any(|problem| problem.code == "F11") {
            let (doc, inspector, node) = (doc.clone(), session.inspector.clone(), node.clone());
            items.push(MenuItem::new("Rename").kbd("F2").icon(IconName::PencilLine).on_select(move |window, cx| {
                doc.update(cx, |doc, cx| doc.select(Selection::node(node.clone()), cx));
                let inspector = inspector.clone();
                window.defer(cx, move |window, cx| inspector.update(cx, |inspector, cx| inspector.focus_name(window, cx)));
            }));
        }
        if let Some(selector) = models::node_model(&found.kind)
            && let Some(model) = catalog.find(&selector)
        {
            if let Some(other) = catalog.same_elsewhere(model) {
                let (doc, node) = (doc.clone(), node.clone());
                let selector = other.selector.clone();
                let same_price = (other.input - model.input).abs() < 1e-9 && (other.output - model.output).abs() < 1e-9;
                items.push(
                    MenuItem::new(format!("Use it through {}", models::provider_name(&other.provider)))
                        .detail(if same_price { "connected · same price" } else { "connected" })
                        .icon(IconName::LayoutGrid)
                        .on_select(move |_, cx| doc.update(cx, |doc, cx| set_model(doc, &node, &selector, cx))),
                );
            }
            if !model.connected {
                let this = this.clone();
                items.push(MenuItem::new(format!("Connect {}…", models::provider_name(&model.provider))).icon(IconName::Plus).on_select(
                    move |_, cx| {
                        let _ = this.update(cx, |_, cx| cx.emit(FlowEditorEvent::OpenProviders));
                    },
                ));
            }
            items.push(MenuItem::new("Pick another model…").icon(IconName::Sparkles).on_select(pick_from_menu(
                this.clone(),
                node.clone(),
                at,
            )));
        }
        // MCP servers missing, signed out or waiting (C03–C05).
        let mcp = doc.read(cx).node_problems(&node).iter().any(|problem| matches!(problem.code, "C03" | "C04" | "C05"));
        if matches!(found.kind, NodeKind::McpTool { .. }) || mcp {
            let this = this.clone();
            items.push(MenuItem::new("Set up MCP servers…").on_select(move |_, cx| {
                let _ = this.update(cx, |_, cx| cx.emit(FlowEditorEvent::OpenMcpSettings));
            }));
        }
        items.push(MenuItem::separator());
        {
            let doc = doc.clone();
            items.push(
                MenuItem::new("Turn this node off")
                    .icon(IconName::Minus)
                    .on_select(move |_, cx| doc.update(cx, |doc, cx| doc.update_whole(&node, None, |node| node.off = true, cx))),
            );
        }
        self.show_menu(items, at, 290., window, cx);
    }

    /// A model for `node` (an agent's, a check's judge), from the picker
    /// `key` opens, at `anchor` (else where its control recorded it).
    fn pick_model(&mut self, node: NodeId, key: String, anchor: Option<Bounds<Pixels>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let Some(found) = session.doc.read(cx).node(&node).cloned() else { return };
        let current = models::node_model(&found.kind).map(|model| Arc::from(geometry::strip_effort(model.trim())));
        // The canvas gets the keys back when the picker closes.
        session.canvas.read(cx).focus_handle(cx).focus(window, cx);
        let doc = session.doc.clone();
        let request = picker::Request::new(key, current);
        let request = if let Some(anchor) = anchor { request.at(anchor) } else { request };
        let request = if found.kind.agent().is_some() { request.tools() } else { request };
        request.open(window, cx, move |model, _, _, cx| doc.update(cx, |doc, cx| set_model(doc, &node, &model, cx)));
    }

    /// "+ Tool": what an agent may use, ticked.
    fn tools_menu(&mut self, node: NodeId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        use dove_flow::model::{Builtin, McpGrants};
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let Some(agent) = doc.read(cx).node(&node).and_then(|found| found.kind.agent()).cloned() else { return };
        let servers: Vec<String> = AgentStore::read_global(cx).mcp_servers().iter().map(|server| server.name.to_string()).collect();
        let state = tools_menu_state(&agent.tools, &servers);
        let apply = |action: ToolsMenuAction| {
            let (doc, node) = (doc.clone(), node.clone());
            move |_: &mut Window, cx: &mut App| {
                doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &node,
                        None,
                        |kind| {
                            if let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = kind {
                                apply_tools_menu_action(&mut agent.tools, &action);
                            }
                        },
                        cx,
                    )
                })
            }
        };
        let mut items = Vec::new();
        if !state.all_selected {
            items.push(MenuItem::new("Select all").on_select(apply(ToolsMenuAction::SelectAll { has_mcp_servers: !servers.is_empty() })));
        }
        if state.any_selected {
            items.push(MenuItem::new("Clear all").on_select(apply(ToolsMenuAction::ClearAll)));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::section("Built in"));
        if state.show_all_builtins_row {
            items.push(MenuItem::new("All built-in").checked(state.all_builtins).on_select(apply(ToolsMenuAction::ToggleAllBuiltins)));
        }
        for (builtin, label) in [
            (Builtin::EditFiles, "Edit files"),
            (Builtin::Terminal, "Terminal"),
            (Builtin::Debugger, "Debugger"),
            (Builtin::Browser, "Browser"),
            (Builtin::Computer, "Computer"),
            (Builtin::Web, "Web search"),
        ] {
            let on = agent.tools.builtin.contains(&builtin);
            items.push(MenuItem::new(label).checked(on).on_select(apply(ToolsMenuAction::ToggleBuiltin(builtin))));
        }
        if state.show_mcp_section {
            items.push(MenuItem::section("MCP servers"));
            if state.show_all_mcp_row {
                // Every server, also the ones set up later: a server unticked
                // below turns it into a list of today's servers.
                items.push(
                    MenuItem::new("All, and ones added later").checked(state.all_mcp).on_select(apply(ToolsMenuAction::ToggleAllMcp)),
                );
            }
            for server in &servers {
                let on = match &agent.tools.mcp {
                    McpGrants::All => true,
                    McpGrants::Some(grants) => grants.contains_key(server),
                };
                items.push(
                    MenuItem::new(geometry::title_case(server))
                        .checked(on)
                        .on_select(apply(ToolsMenuAction::ToggleMcpServer { server: server.clone(), installed: servers.clone() })),
                );
            }
            for server in &state.extra_granted_servers {
                items.push(
                    MenuItem::new(geometry::title_case(server))
                        .detail("not installed")
                        .checked(true)
                        .on_select(apply(ToolsMenuAction::ToggleMcpServer { server: server.clone(), installed: servers.clone() })),
                );
            }
        }
        let this = cx.entity().downgrade();
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Add MCP server…").icon(IconName::Plus).on_select(move |_, cx| {
            let _ = this.update(cx, |_, cx| cx.emit(FlowEditorEvent::OpenMcpSettings));
        }));
        self.show_menu(items, at, 240., window, cx);
    }

    /// "Add an input": every other node's output that can feed `node`.
    fn inputs_menu(&mut self, node: NodeId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let read = doc.read(cx);
        let swarms = read.flow().swarms.clone();
        let Some(target) = read.node(&node).cloned() else { return };
        let Some(input) = dove_flow::ports::find(&target.kind, &swarms, &dove_flow::model::PortId::new("inputs")) else { return };
        let taken: Vec<PortRef> = read.graph().wires.iter().filter(|wire| wire.to.node == node).map(|wire| wire.from.clone()).collect();
        let mut items = Vec::new();
        for other in read.graph().nodes.iter().filter(|other| other.id != node) {
            for port in dove_flow::ports::ports(&other.kind, &swarms) {
                let from = PortRef { node: other.id.clone(), port: port.id.clone() };
                if port.dir != dove_flow::ports::PortDir::Out || port.ty != dove_flow::ports::PortType::Data || taken.contains(&from) {
                    continue;
                }
                let Some(kind) = dove_flow::ports::infer(&port, &input) else { continue };
                let label = if port.label.is_empty() { port.id.to_string() } else { port.label.clone() };
                let wire = Wire::new(WireId::new(""), kind, from, PortRef { node: node.clone(), port: input.id.clone() });
                let doc = doc.clone();
                items.push(MenuItem::new(label).detail(format!("from {}", geometry::node_title(&swarms, other))).on_select(
                    move |_, cx| {
                        let wire = wire.clone();
                        doc.update(cx, |doc, cx| doc.connect(wire, None, cx));
                    },
                ));
            }
        }
        if items.is_empty() {
            self.show_notice("No other node gives anything yet.".into(), cx);
            return;
        }
        self.show_menu(items, at, 260., window, cx);
    }

    /// "Add an agent it can ask": other agents/teams in the current graph.
    fn ask_menu(&mut self, node: NodeId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let read = doc.read(cx);
        let swarms = read.flow().swarms.clone();
        let taken: BTreeSet<NodeId> = read
            .graph()
            .wires
            .iter()
            .filter(|wire| geometry::is_ask(wire) && wire.from.node == node)
            .map(|wire| wire.to.node.clone())
            .collect();
        let this = cx.entity().downgrade();
        let mut items = Vec::new();
        for other in read.graph().nodes.iter().filter(|other| {
            other.id != node && (other.kind.agent().is_some() || matches!(other.kind, NodeKind::Swarm { .. })) && !taken.contains(&other.id)
        }) {
            let doc = doc.clone();
            let this = this.clone();
            let from = node.clone();
            let to = other.id.clone();
            let copies = other.kind.agent().map_or(1, |agent| agent.limits.copies);
            let label = geometry::node_title(&swarms, other);
            items.push(MenuItem::new(label).on_select(move |window, cx| {
                let mut ask = dove_flow::model::Ask::default();
                ask.max = ask.max.max(copies.min(u16::from(u8::MAX)) as u8);
                let mut wire = Wire::new(
                    WireId::new(""),
                    WireKind::HandsWorkTo,
                    PortRef { node: from.clone(), port: dove_flow::model::PortId::new("hands") },
                    PortRef { node: to.clone(), port: dove_flow::model::PortId::new("task") },
                );
                wire.ask = Some(ask);
                let id = doc.update(cx, |doc, cx| {
                    doc.connect(wire, None, cx);
                    doc.graph().wires.last().map(|wire| wire.id.clone())
                });
                if let Some(id) = id {
                    let _ = this.update(cx, |editor, cx| editor.open_wire(id, at, window, cx));
                }
            }));
        }
        if items.is_empty() {
            self.show_notice("No other agent or team left to ask.".into(), cx);
            return;
        }
        self.show_menu(items, at, 240., window, cx);
    }

    /// "Add a peer it can talk to": other agents/teams in the graph plus own copies.
    fn talk_menu(&mut self, node: NodeId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let read = doc.read(cx);
        let swarms = read.flow().swarms.clone();
        let has_peer = |peer: &NodeId| {
            read.graph().wires.iter().any(|wire| {
                geometry::is_talk(wire)
                    && ((wire.from.node == node && &wire.to.node == peer) || (&wire.from.node == peer && wire.to.node == node))
            })
        };
        let mut items = Vec::new();
        for other in read.graph().nodes.iter().filter(|other| {
            other.id != node && (other.kind.agent().is_some() || matches!(other.kind, NodeKind::Swarm { .. })) && !has_peer(&other.id)
        }) {
            let doc = doc.clone();
            let from = node.clone();
            let to = other.id.clone();
            let label = geometry::node_title(&swarms, other);
            items.push(MenuItem::new(label).on_select(move |_, cx| {
                let wire = Wire::new(
                    WireId::new(""),
                    WireKind::CanTalk,
                    PortRef { node: from.clone(), port: dove_flow::model::PortId::new("talk") },
                    PortRef { node: to.clone(), port: dove_flow::model::PortId::new("talk") },
                );
                doc.update(cx, |doc, cx| doc.connect(wire, None, cx));
            }));
        }
        if !has_peer(&node) {
            if !items.is_empty() {
                items.push(MenuItem::separator());
            }
            let doc = doc.clone();
            let self_node = node.clone();
            items.push(MenuItem::new("Own copies (this agent)").detail("copies talk to each other").on_select(move |_, cx| {
                let wire = Wire::new(
                    WireId::new(""),
                    WireKind::CanTalk,
                    PortRef { node: self_node.clone(), port: dove_flow::model::PortId::new("talk") },
                    PortRef { node: self_node.clone(), port: dove_flow::model::PortId::new("talk") },
                );
                doc.update(cx, |doc, cx| doc.connect(wire, None, cx));
            }));
        }
        if items.is_empty() {
            self.show_notice("It can already talk to every agent here.".into(), cx);
            return;
        }
        self.show_menu(items, at, 260., window, cx);
    }

    fn open_wire(&mut self, wire: WireId, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let (purpose_text, ask) = doc.read(cx).wire(&wire).map_or((String::new(), false), |wire| {
            (wire.ask.as_ref().map(|ask| ask.purpose.clone()).unwrap_or_default(), geometry::is_ask(wire))
        });
        // A new "can ask" says what for first.
        let fresh = ask && purpose_text.is_empty();
        let purpose =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 3).placeholder("what it can ask for").default_value(purpose_text));
        if fresh {
            purpose.update(cx, |purpose, cx| purpose.focus(window, cx));
        }
        let id = wire.clone();
        let subscription = cx.subscribe(&purpose, move |_, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                doc.update(cx, |doc, cx| {
                    if let Some(mut after) = doc.wire(&id).cloned() {
                        after.ask.get_or_insert_with(Default::default).purpose = text;
                        doc.put_wire(after, cx);
                    }
                });
            }
        });
        self.popover = Some(Popover::Wire { wire, at, purpose, _subscription: subscription });
        cx.notify();
    }

    fn open_comment(&mut self, id: String, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let doc = session.doc.clone();
        let text =
            doc.read(cx).graph().comments.iter().find(|comment| comment.id == id).map(|comment| comment.text.clone()).unwrap_or_default();
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title").default_value(text));
        title.update(cx, |title, cx| title.focus(window, cx));
        let subscription = cx.subscribe(&title, move |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = state.read(cx).value().to_string();
                doc.update(cx, |doc, cx| {
                    let mut comments = doc.graph().comments.clone();
                    if let Some(comment) = comments.iter_mut().find(|comment| comment.id == id) {
                        comment.text = text;
                    }
                    doc.set_comments(comments, Some("comment"), cx);
                });
            }
            InputEvent::PressEnter { .. } => {
                this.popover = None;
                cx.notify();
            }
            _ => {}
        });
        self.popover = Some(Popover::Comment { at, title, _subscription: subscription });
        cx.notify();
    }

    fn start_title_rename(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let original = {
            let doc = session.doc.read(cx);
            match &target {
                RenameTarget::Flow => doc.flow().name.clone(),
                RenameTarget::Swarm(swarm) => doc.flow().swarms.get(swarm).map(|s| s.name.clone()).unwrap_or_default(),
            }
        };
        let placeholder = match &target {
            RenameTarget::Flow => "Flow name",
            RenameTarget::Swarm(_) => "Team name",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(original.clone()));
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.commit_title_rename(true, window, cx),
            InputEvent::Blur => this.commit_title_rename(false, window, cx),
            _ => {}
        });
        self.title_rename = Some(TitleRename { target, original, input, _subscription: subscription });
        cx.notify();
    }

    fn commit_title_rename(&mut self, refocus_canvas: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.title_rename.take() else { return };
        let next = rename.input.read(cx).value().trim().to_owned();
        if let Some(session) = &self.session {
            if !next.is_empty() && next != rename.original {
                session.doc.update(cx, |doc, cx| match rename.target {
                    RenameTarget::Flow => doc.update_meta(None, |meta| meta.name = next, cx),
                    RenameTarget::Swarm(swarm) => doc.rename_swarm(&swarm, next, cx),
                });
            }
            if refocus_canvas {
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        if self.title_rename.take().is_some() {
            if let Some(session) = &self.session {
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // This listens before anything inside (capture), so it closes what
        // floats on top itself: a popover, the search, a menu. (The model
        // picker takes its own keys.)
        let search = self.search.take().is_some();
        let sheet = self.session.as_ref().is_some_and(|session| session.inspector.update(cx, |inspector, cx| inspector.close_sheets(cx)));
        if self.popover.take().is_some() || search || self.menu.take().is_some() || sheet {
            if let Some(session) = &self.session {
                session.canvas.update(cx, |canvas, cx| canvas.set_pending(None, cx));
                let focus = session.canvas.read(cx).focus_handle(cx);
                focus.focus(window, cx);
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(session) = &self.session {
            let canvas_focus = session.canvas.read(cx).focus_handle(cx);
            if !canvas_focus.contains_focused(window, cx) && self.mode == Mode::Edit {
                canvas_focus.focus(window, cx);
                cx.stop_propagation();
            }
        }
    }

    // Drawing.

    fn render_header(&self, session: &Session, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A run replaying (Runs): its own title and right side; back goes to the runs.
        let replay_title = session.runs.as_ref().filter(|_| self.mode == Mode::Runs).and_then(|runs| runs.read(cx).header_title(cx));
        let replaying = replay_title.is_some();
        session.canvas.update(cx, |canvas, cx| canvas.set_replaying(replaying, cx));
        let doc = session.doc.read(cx);
        let flow = doc.flow();
        let scope = doc.scope().to_vec();
        let names = doc.scope_names();
        let errors = doc.error_count();
        let safety_count = doc.proof().violations.len();
        let can_make_safe = doc.can_make_safe();
        let inside = !scope.is_empty();
        let trying = session.trying.as_ref().map(|trying| trying.read(cx));
        let running = trying.is_some_and(Trying::running);
        let flow_cost = models::run_cost(flow);
        let template = self.is_template_copy(cx);

        let back = h_flex()
            .id("flow-back")
            .flex_none()
            .h(px(23.))
            .pl(px(6.))
            .pr(px(8.))
            .gap(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .cursor_pointer()
            .hover({
                let hover = t.surface_hover;
                move |style| style.bg(hover)
            })
            .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
            .child(div().text_size(px(12.)).text_color(t.text).child(if replaying {
                "Runs"
            } else if inside {
                "Flow"
            } else if template {
                "Templates"
            } else {
                "Flows"
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if replaying {
                    if let Some(runs) = this.session.as_ref().and_then(|session| session.runs.clone()) {
                        runs.update(cx, |runs, cx| runs.leave_replay(cx));
                    }
                } else if inside {
                    if let Some(session) = &this.session {
                        session.doc.update(cx, |doc, cx| {
                            doc.leave(cx);
                        });
                    }
                } else {
                    this.back_to_flows(true, window, cx);
                }
            }));

        // A template's copy shows the template's own look (Fix failing tests: an indigo flask).
        let (tile_icon, tile_color) = if inside {
            (IconName::Bot, t.blue)
        } else if template {
            let (icon, hue) = crate::pages::flows::data::template_look(flow.template.as_deref().unwrap_or_default());
            (icon, hue.color(t))
        } else {
            (IconName::GitFork, t.orange)
        };
        let tile =
            div().flex_none().size(px(28.)).rounded(px(8.)).bg(with_alpha(tile_color, 0x2e)).flex().items_center().justify_center().child(
                Icon::new(tile_icon)
                    .size(px(if inside {
                        19.
                    } else if template {
                        15.
                    } else {
                        13.
                    }))
                    .text_color(tile_color),
            );

        let title: AnyElement = match replay_title {
            Some(title) => title,
            None if inside => {
                let mut crumb = h_flex().gap(px(5.)).child(
                    div()
                        .id("flow-crumb-top")
                        .text_size(px(14.))
                        .text_color(t.text_muted)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(session) = &this.session {
                                session.doc.update(cx, |doc, cx| doc.leave_to(0, cx));
                            }
                        }))
                        .child(flow.name.clone()),
                );
                let depth = names.len();
                let current_swarm = doc.scope_swarm();
                for (ix, name) in names.iter().enumerate() {
                    let last = ix + 1 == depth;
                    let editing_swarm = last
                        && current_swarm.as_ref().is_some_and(|swarm| {
                            self.title_rename.as_ref().is_some_and(|r| r.target == RenameTarget::Swarm(swarm.clone()))
                        });
                    let crumb_el: AnyElement = if editing_swarm && let Some(rename) = &self.title_rename {
                        h_flex()
                            .id("flow-title-input")
                            .h(px(24.))
                            .w(px(190.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.accent)
                            .child(Input::new(&rename.input).appearance(false).px_0().py_0().text_size(px(13.5)))
                            .into_any_element()
                    } else if last {
                        let hover = t.surface_hover;
                        let swarm_target = current_swarm.clone();
                        h_flex()
                            .id(("flow-crumb", ix))
                            .group("flow-title")
                            .h(px(22.))
                            .px(px(5.))
                            .gap(px(5.))
                            .rounded(px(5.))
                            .when_some(swarm_target, |row, swarm| {
                                row.cursor_pointer()
                                    .hover(move |style| style.bg(hover))
                                    .managed_tooltip(|window, cx| Tooltip::new("Click to rename team").build(window, cx))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.start_title_rename(RenameTarget::Swarm(swarm.clone()), window, cx);
                                    }))
                            })
                            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .opacity(0.4)
                                    .group_hover("flow-title", |style| style.opacity(1.))
                                    .child(Icon::new(IconName::Pencil).size(px(11.)).text_color(t.text_muted)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .id(("flow-crumb", ix))
                            .text_size(px(14.))
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Some(session) = &this.session {
                                    session.doc.update(cx, |doc, cx| doc.leave_to(ix + 1, cx));
                                }
                            }))
                            .child(name.clone())
                            .into_any_element()
                    };
                    crumb = crumb.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)).child(crumb_el);
                }
                let from = names.last().cloned().unwrap_or_default();
                v_flex()
                    .min_w_0()
                    .gap(px(1.))
                    .child(crumb)
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("A team inside the flow. Double-clicked from the {from} node.")),
                    )
                    .into_any_element()
            }
            None => {
                let name_row: AnyElement = match self.title_rename.as_ref().filter(|r| r.target == RenameTarget::Flow) {
                    Some(rename) => h_flex()
                        .id("flow-title-input")
                        .h(px(24.))
                        .w(px(220.))
                        .px(px(6.))
                        .rounded(px(5.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.accent)
                        .child(Input::new(&rename.input).appearance(false).px_0().py_0().text_size(px(13.5)))
                        .into_any_element(),
                    None => {
                        let hover = t.surface_hover;
                        h_flex()
                            .id("flow-title")
                            .group("flow-title")
                            .min_w_0()
                            .h(px(22.))
                            .px(px(5.))
                            .ml(px(-5.))
                            .gap(px(5.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .managed_tooltip(|window, cx| Tooltip::new("Click to rename flow").build(window, cx))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_title_rename(RenameTarget::Flow, window, cx);
                            }))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(flow.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .opacity(0.4)
                                    .group_hover("flow-title", |style| style.opacity(1.))
                                    .child(Icon::new(IconName::Pencil).size(px(11.)).text_color(t.text_muted)),
                            )
                            .into_any_element()
                    }
                };
                v_flex()
                    .min_w_0()
                    .gap(px(1.))
                    .child(h_flex().min_w_0().w_full().child(name_row))
                    .child(div().w_full().truncate().text_size(px(11.5)).text_color(t.text_muted).child(if template {
                        "Your copy of a Dove template".to_owned()
                    } else {
                        flow.summary.clone()
                    }))
                    .into_any_element()
            }
        };

        let mode_ix = match self.mode {
            Mode::Edit => 0,
            Mode::Runs => 1,
            Mode::Versions => 2,
        };
        let weak = cx.entity().downgrade();
        let live_for_flow: Option<(String, dove_flow::FlowId)> =
            (!replaying).then(|| crate::flow_runs::live_run_of(flow.id.as_str(), cx).map(|run_id| (run_id, flow.id.clone()))).flatten();
        let modes = h_flex()
            .pl(px(12.))
            .gap(px(8.))
            .child(ui::options("flow-mode", &["Edit", "Runs", "Versions"], mode_ix, t, move |ix, window, cx| {
                let _ = weak.update(cx, |this, cx| this.set_mode([Mode::Edit, Mode::Runs, Mode::Versions][ix], window, cx));
            }))
            .when_some(live_for_flow, |row, (run_id, flow_id)| {
                let flow_snapshot = flow.clone();
                row.child(
                    h_flex()
                        .id("flow-header-watch-live")
                        .flex_none()
                        .h(px(23.))
                        .px(px(9.))
                        .gap(px(6.))
                        .rounded(px(6.))
                        .bg(with_alpha(t.blue, 0x22))
                        .border_1()
                        .border_color(with_alpha(t.blue, 0x55))
                        .cursor_pointer()
                        .child(crate::kit::spinner(11., t.blue))
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Watch live"))
                        .on_click(move |_, window, cx| {
                            crate::flow_runs::open_live_run(flow_id.clone(), run_id.clone(), Some(flow_snapshot.clone()), window, cx);
                        }),
                )
            });

        // What's going on.
        let state: SharedString = if running {
            "Trying with a sample request".into()
        } else if errors > 0 {
            if errors == 1 {
                "1 problem · Try it is off until it's fixed".into()
            } else {
                format!("{errors} problems · Try it is off until they're fixed").into()
            }
        } else if let Some(ai) = doc.ai() {
            match ai.nodes.len() + usize::from(ai.nodes.is_empty()) {
                1 => "1 change to keep".into(),
                n => format!("{n} changes to keep").into(),
            }
        } else if self.mode == Mode::Versions
            && let Some(comparing) = session.versions.as_ref().and_then(|versions| versions.read(cx).comparing())
        {
            comparing.into()
        } else {
            match (doc.place(), doc.save_state()) {
                (None, _) if self.deleted.is_some() => "Deleted · as its run ran it".into(),
                (None, _) => "Not saved yet".into(),
                (_, SaveState::Saved) if inside => "Saved".into(),
                (_, SaveState::Saved) => "Saved · applies to new runs".into(),
                (_, SaveState::Pending | SaveState::Saving) => "Saving…".into(),
                (_, SaveState::Failed(err)) => format!("Not saved: {err}").into(),
            }
        };
        let state_color = if errors > 0 && !running {
            t.red
        } else if (template || self.deleted.is_some()) && doc.place().is_none() {
            t.yellow
        } else {
            t.text_muted
        };

        let share: AnyElement = match flow_ref(doc) {
            Some(at) => {
                let weak = cx.entity().downgrade();
                let on_moved: share::OnMoved = Rc::new(move |at, window, cx| {
                    let _ = weak.update(cx, |this, cx| this.reopen(at, window, cx));
                });
                share::share_button(at, on_moved, cx)
            }
            None => h_flex()
                .gap(px(10.))
                .when(template, |row| {
                    row.child(
                        ui::outline("flow-discard", "Discard", None, t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.back_to_flows(false, window, cx))),
                    )
                })
                .child(
                    if self.deleted.is_some() {
                        ui::blue("flow-save", "Restore flow", t)
                    } else if template {
                        ui::blue("flow-save", "Save flow", t)
                    } else {
                        ui::outline("flow-save", "Save flow", Some(IconName::Save), t)
                    }
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.save_flow(cx);
                    })),
                )
                .into_any_element(),
        };

        let cost_text = if inside {
            let team: f64 = scope_cost(doc);
            format!("about {} of the {} run", ui::money(team), ui::money(flow_cost))
        } else {
            format!("about {} a run", ui::money(flow_cost))
        };
        let cost = div()
            .flex_none()
            .h(px(21.))
            .px(px(9.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(t.surface_subtle)
            .text_size(px(12.))
            .text_color(t.text_secondary)
            .child(cost_text);

        let start_ix = flow.graph.nodes.iter().find_map(|node| start_index(&node.kind)).unwrap_or(0);
        let starts = (!inside).then(|| {
            ui::select("flow-starts", STARTS[start_ix].1, None, t).on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let weak = cx.entity().downgrade();
                let items = STARTS
                    .iter()
                    .enumerate()
                    .map(|(ix, (_, label, _))| {
                        let weak = weak.clone();
                        MenuItem::new(*label).checked(ix == start_ix).on_select(move |_, cx| {
                            let _ = weak.update(cx, |this, cx| this.set_start(ix, cx));
                        })
                    })
                    .collect();
                this.show_menu(items, event.position(), 240., window, cx);
            }))
        });

        let try_button = if running {
            h_flex()
                .id("flow-stop")
                .flex_none()
                .h(px(23.))
                .pl(px(10.))
                .pr(px(12.))
                .gap(px(6.))
                .rounded(px(7.))
                .border_1()
                .border_color(t.red)
                .cursor_pointer()
                .child(Icon::new(IconName::Square).size(px(13.)).text_color(t.red))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.red).child("Stop"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(trying) = this.session.as_ref().and_then(|session| session.trying.clone()) {
                        trying.update(cx, |trying, cx| trying.stop(cx));
                    }
                }))
                .into_any_element()
        } else {
            ui::white("flow-try", "Try it", Some(IconName::Play), t)
                .when(errors > 0, |button| button.opacity(0.5))
                .managed_tooltip(move |window, cx| {
                    Tooltip::new(if errors > 0 { "Fix the flow's problem first" } else { "Run it on a copy of your files" })
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.try_it(window, cx)))
                .into_any_element()
        };

        let make_safe_pill = (self.mode == Mode::Edit && self.deleted.is_none() && !replaying && !running && errors == 0 && can_make_safe)
            .then(|| {
                let label = if safety_count == 1 { "Make safe ($0)".to_owned() } else { format!("Make safe · {safety_count} ($0)") };
                let tip = format!(
                    "Fix {} formal safety {} deterministically without calling an LLM",
                    safety_count,
                    if safety_count == 1 { "warning" } else { "warnings" }
                );
                h_flex()
                    .id("flow-header-make-safe")
                    .flex_none()
                    .h(px(23.))
                    .px(px(8.))
                    .gap(px(5.))
                    .rounded(px(6.))
                    .bg(with_alpha(t.yellow, 0x22))
                    .border_1()
                    .border_color(with_alpha(t.yellow, 0x55))
                    .cursor_pointer()
                    .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(Icon::new(IconName::ShieldCheck).size(px(12.)).text_color(t.yellow))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(session) = &this.session {
                            let msg = match session.doc.update(cx, |doc, cx| doc.make_safe(cx)) {
                                Ok(note) => note,
                                Err(err) => err,
                            };
                            this.show_notice(msg.into(), cx);
                        }
                    }))
            });

        let default_btn: Option<AnyElement> = (!replaying && !inside && !template)
            .then(|| {
                let at = flow_ref(doc)?;
                let root = self.cwd.clone();
                let key = root.as_deref().map(dove_flow::store::project_key);
                let (index, _, _) = crate::pages::flows::default_team::library_snapshot(root.as_deref(), cx);
                let state = crate::pages::flows::default_team::status_of(&at.index_id(), &index, key.as_deref());
                let (label, active) = crate::pages::flows::default_team::editor_button_label(state);
                let flow_snap = flow.clone();
                let icon = if active { IconName::Check } else { IconName::Workflow };
                let icon_color = if active { t.blue } else { t.text_secondary };
                let text_color = if active { t.blue } else { t.text };
                let chevron_color = if active { t.blue } else { t.text_muted };
                Some(
                    h_flex()
                        .id("flow-default-team")
                        .flex_none()
                        .h(px(23.))
                        .pl(px(9.))
                        .pr(px(7.))
                        .gap(px(5.))
                        .rounded(px(6.))
                        .border_1()
                        .when(active, |btn| btn.bg(with_alpha(t.blue, 0x1f)).border_color(with_alpha(t.blue, 0x55)))
                        .when(!active, |btn| btn.border_color(t.border_strong))
                        .cursor_pointer()
                        .hover(|btn| btn.bg(if active { with_alpha(t.blue, 0x2c) } else { t.surface_hover }))
                        .child(Icon::new(icon).size(px(13.)).text_color(icon_color))
                        .child(
                            div()
                                .text_size(px(12.))
                                .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                                .text_color(text_color)
                                .child(label),
                        )
                        .child(Icon::new(IconName::ChevronDown).size(px(13.)).text_color(chevron_color))
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            let items =
                                crate::pages::flows::default_team::flow_editor_menu_items(&at, Some(&flow_snap), root.clone(), None, cx);
                            this.show_menu(items, event.position(), crate::pages::flows::default_team::MENU_W, window, cx);
                        }))
                        .into_any_element(),
                )
            })
            .flatten();

        let right: Option<AnyElement> =
            session.runs.as_ref().filter(|_| self.mode == Mode::Runs).and_then(|runs| runs.read(cx).header_right(cx));
        let _ = window;
        h_flex()
            .id("flow-header")
            .flex_none()
            .w_full()
            .h(px(HEADER_H))
            .pl(px(12.))
            .pr(px(14.))
            .gap(px(10.))
            .bg(t.chrome_bg)
            .child(back)
            .child(tile)
            .child(div().min_w_0().child(title))
            // A template's copy has nothing to run or compare yet.
            .when(!template, |row| row.child(modes))
            .child(div().flex_1())
            .children(right)
            .children(make_safe_pill)
            .when(!replaying, |row| {
                row.child(
                    div()
                        .id("flow-state")
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(state_color)
                        .child(state)
                        .when(errors > 0 && !running, |line| {
                            line.cursor_pointer().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reveal_problem(cx)))
                        }),
                )
            })
            .children(default_btn)
            .when(!replaying, |row| row.child(share))
            .when(!replaying && !template, |row| row.child(cost).children(starts))
            .when(!replaying && !template, |row| row.child(try_button))
            .into_any_element()
    }

    fn render_left(&self, session: &Session, width: f32, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if let Some(trying) = &session.trying {
            return div().flex_none().w(px(width)).h_full().bg(t.chrome_bg).child(trying.clone()).into_any_element();
        }
        let tab = |id: &'static str, label: &'static str, which: Left, this: &Self, cx: &mut Context<Self>| {
            let selected = this.left == which;
            let ai = which == Left::Ai;
            let hover = t.surface_hover;
            h_flex()
                .id(id)
                .flex_none()
                .h(px(23.))
                .pl(px(if ai { 8. } else { 9. }))
                .pr(px(9.))
                .gap(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(selected && ai, |tab| tab.bg(with_alpha(t.purple, 0x29)))
                .when(selected && !ai, |tab| tab.bg(t.surface_active))
                .when(!selected, |tab| tab.hover(move |style| style.bg(hover)))
                .when(ai, |tab| tab.child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple)))
                .child(
                    div()
                        .text_size(px(12.5))
                        .when(selected, |label| label.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!selected, |label| label.text_color(t.text_secondary))
                        .child(label),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.left = which;
                    if which == Left::Ai
                        && let Some(session) = &this.session
                    {
                        session.ai.update(cx, |ai, cx| ai.focus_with("", window, cx));
                    }
                    cx.notify();
                }))
        };
        let tabs = h_flex()
            .flex_none()
            .w_full()
            .h(px(TABS_H))
            .px(px(8.))
            .gap(px(2.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(tab("flow-tab-ai", "Build with AI", Left::Ai, self, cx))
            .child(tab("flow-tab-nodes", "Nodes", Left::Nodes, self, cx))
            .child(tab("flow-tab-flow", "Flow", Left::Flow, self, cx));
        let body: AnyElement = match self.left {
            Left::Ai => session.ai.clone().into_any_element(),
            Left::Nodes => self.palette.clone().into_any_element(),
            Left::Flow => session.flow_tab.clone().into_any_element(),
        };
        v_flex()
            .flex_none()
            .w(px(width))
            .h_full()
            .bg(t.chrome_bg)
            .child(tabs)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_right(&self, session: &Session, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if let Some(trying) = &session.trying {
            let doc = session.doc.read(cx);
            if let Some(node) = doc.selection().single_node().and_then(|id| doc.node(id)).cloned()
                && let Some(panel) = trying.read(cx).node_panel(&node, doc.flow(), t, cx)
            {
                return div()
                    .id("flow-run-details")
                    .flex_none()
                    .w(px(ui::RIGHT_W))
                    .h_full()
                    .bg(t.chrome_bg)
                    .overflow_y_scroll()
                    .child(panel)
                    .into_any_element();
            }
        }
        session.inspector.clone().into_any_element()
    }

    fn render_popover(&self, t: &Tokens, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.session.as_ref()?;
        // Each card and where it opens, in window coordinates: an ask's
        // under its pill, a loop's above its wire, a comment's under its title.
        let (card, place) = match self.popover.as_ref()? {
            Popover::Comment { at, title, .. } => (
                ui::floating("flow-comment-title", 260., t)
                    .p(px(10.))
                    .child(ui::field_box(t).h(px(28.)).child(Input::new(title).appearance(false).px_0().py_0().text_size(px(12.5)))),
                point(at.x, at.y + px(8.)),
            ),
            Popover::Wire { wire, at, purpose, .. } => {
                let doc = session.doc.read(cx);
                let wire = doc.wire(wire)?.clone();
                let graph = doc.graph();
                let swarms = &doc.flow().swarms;
                let name = |id: &NodeId| graph.node(id).map(|node| geometry::node_title(swarms, node)).unwrap_or_default();
                let doc_entity = session.doc.clone();
                if geometry::is_talk(&wire) {
                    let self_loop = wire.from.node == wire.to.node;
                    let (a, b) = (name(&wire.from.node), name(&wire.to.node));
                    let dot = |id: &NodeId| graph.node(id).map_or(t.text_muted, |node| node_card::hue(geometry::node_color(node), t));
                    let remove = {
                        let doc = doc_entity.clone();
                        let id = wire.id.clone();
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            doc.update(cx, |doc, cx| {
                                if let Some(edit) =
                                    edit::Edit::remove(doc.flow(), doc.scope(), &BTreeSet::new(), &BTreeSet::from([id.clone()]))
                                {
                                    doc.apply(edit, cx);
                                }
                            });
                            this.popover = None;
                            cx.notify();
                        })
                    };
                    let head = if self_loop {
                        h_flex()
                            .gap(px(6.))
                            .child(ui::dot(dot(&wire.from.node)))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(a.clone()))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child("copies can talk"))
                    } else {
                        h_flex()
                            .gap(px(6.))
                            .child(ui::dot(dot(&wire.from.node)))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(a.clone()))
                            .child(Icon::new(IconName::MessageCircle).size(px(13.)).text_color(t.flow.talk))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child("can talk"))
                            .child(ui::dot(dot(&wire.to.node)))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(b.clone()))
                    };
                    let desc = if self_loop {
                        format!("Copies of {a} can message each other directly on the bus while running.")
                    } else {
                        format!("{a} and {b} can message each other directly on the bus while running.")
                    };
                    let card = ui::floating("flow-talk", 300., t).p(px(14.)).child(
                        v_flex()
                            .gap(px(10.))
                            .child(head)
                            .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(desc))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(div().flex_1())
                                    .child(ui::outline("flow-talk-remove", "Remove", None, t).on_click(remove))
                                    .child(ui::white("flow-talk-done", "Done", None, t).on_click(cx.listener(
                                        |this, _: &ClickEvent, _, cx| {
                                            this.popover = None;
                                            cx.notify();
                                        },
                                    ))),
                            ),
                    );
                    (card, point(at.x - px(8.), at.y + px(18.)))
                } else if geometry::is_ask(&wire) {
                    let ask = wire.ask.clone().unwrap_or_default();
                    let (asker, asked) = (name(&wire.from.node), name(&wire.to.node));
                    let put = {
                        let doc = doc_entity.clone();
                        let wire = wire.clone();
                        Rc::new(move |change: &dyn Fn(&mut dove_flow::model::Ask), cx: &mut App| {
                            let mut after = wire.clone();
                            change(after.ask.get_or_insert_with(Default::default));
                            doc.update(cx, |doc, cx| doc.put_wire(after, cx));
                        })
                    };
                    let max = ask.max;
                    let step = put.clone();
                    let flip = put.clone();
                    let both = ask.both_ways;
                    let remove = {
                        let doc = doc_entity.clone();
                        let id = wire.id.clone();
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            doc.update(cx, |doc, cx| {
                                if let Some(edit) =
                                    edit::Edit::remove(doc.flow(), doc.scope(), &BTreeSet::new(), &BTreeSet::from([id.clone()]))
                                {
                                    doc.apply(edit, cx);
                                }
                            });
                            this.popover = None;
                            cx.notify();
                        })
                    };
                    let dot = |id: &NodeId| graph.node(id).map_or(t.text_muted, |node| node_card::hue(geometry::node_color(node), t));
                    let purpose_focused = Focusable::focus_handle(purpose.read(cx), cx).is_focused(window);
                    let card = ui::floating("flow-ask", 320., t).p(px(14.)).child(
                        v_flex()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(ui::dot(dot(&wire.from.node)))
                                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(asker))
                                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("can ask"))
                                    .child(ui::dot(dot(&wire.to.node)))
                                    .child(
                                        div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(asked.clone()),
                                    ),
                            )
                            .child(
                                v_flex().gap(px(6.)).child(div().text_size(px(11.5)).text_color(t.text_secondary).child("What for")).child(
                                    div()
                                        .w_full()
                                        .px(px(5.))
                                        .py(px(6.))
                                        .rounded(px(7.))
                                        .bg(t.input_bg)
                                        .border_1()
                                        .border_color(if purpose_focused { t.accent } else { t.border_default })
                                        .child(Textarea::new(purpose).appearance(false).xsmall().text_size(px(12.5))),
                                ),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .child(div().text_size(px(12.5)).text_color(t.text).child("At most"))
                                    .child(ui::stepper("flow-ask-max", max.to_string(), "times", t, move |up, _, cx| {
                                        let next = if up { max.saturating_add(1).min(20) } else { max.saturating_sub(1).max(1) };
                                        step(&move |ask: &mut dove_flow::model::Ask| ask.max = next, cx)
                                    }))
                                    .child(div().flex_1())
                                    .child(crate::kit::toggle("flow-ask-both", both, t, move |on, _, cx| {
                                        flip(&move |ask: &mut dove_flow::model::Ask| ask.both_ways = on, cx)
                                    }))
                                    .child(div().text_size(px(12.5)).text_color(t.text).child("Both ways")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(16.))
                                    .text_color(t.text_muted)
                                    .child(format!("{asked} answers with its own model and tools. Each question is shown in the run.")),
                            )
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(div().flex_1())
                                    .child(ui::outline("flow-ask-remove", "Remove", None, t).on_click(remove))
                                    .child(ui::white("flow-ask-done", "Done", None, t).on_click(cx.listener(
                                        |this, _: &ClickEvent, _, cx| {
                                            this.popover = None;
                                            cx.notify();
                                        },
                                    ))),
                            ),
                    );
                    (card, point(at.x - px(8.), at.y + px(18.)))
                } else {
                    let back_to = name(&wire.to.node);
                    let from = name(&wire.from.node);
                    let times = wire.retry.unwrap_or(2);
                    let after = wire.after_limit;
                    let step = {
                        let doc = doc_entity.clone();
                        let id = wire.id.clone();
                        move |up: bool, _: &mut Window, cx: &mut App| {
                            let next = if up { times.saturating_add(1).min(20) } else { times.saturating_sub(1).max(1) };
                            doc.update(cx, |doc, cx| doc.set_retry(&id, Some(next), cx));
                        }
                    };
                    let after_select = {
                        let doc = doc_entity.clone();
                        let wire = wire.clone();
                        ui::select("flow-loop-after", if after == AfterLimit::GoOn { "Go on anyway" } else { "Stop and tell me" }, None, t)
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                let items = [(AfterLimit::StopAndTell, "Stop and tell me"), (AfterLimit::GoOn, "Go on anyway")]
                                    .into_iter()
                                    .map(|(choice, label)| {
                                        let doc = doc.clone();
                                        let wire = wire.clone();
                                        MenuItem::new(label).checked(choice == after).on_select(move |_, cx| {
                                            let after = Wire { after_limit: choice, ..wire.clone() };
                                            doc.update(cx, |doc, cx| doc.put_wire(after, cx));
                                        })
                                    })
                                    .collect();
                                this.show_menu(items, event.position(), 200., window, cx);
                            }))
                    };
                    let label = |text: &'static str| div().w(px(62.)).flex_none().text_size(px(12.5)).text_color(t.text).child(text);
                    let card = ui::floating("flow-loop", 300., t).p(px(14.)).child(
                        v_flex()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(format!("Going back to {back_to}")),
                            )
                            .child(h_flex().gap(px(8.)).child(label("At most")).child(ui::stepper(
                                "flow-loop-times",
                                times.to_string(),
                                "times",
                                t,
                                step,
                            )))
                            .child(h_flex().gap(px(8.)).child(label("After that")).child(after_select))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(16.))
                                    .text_color(t.text_muted)
                                    .child(format!("Each time, {back_to} also gets what {from} said was missing.")),
                            ),
                    );
                    (card, point(at.x - px(35.), at.y - px(117.)))
                }
            }
        };
        Some(
            deferred(anchored().position(place).snap_to_window_with_margin(px(8.)).child(card.on_mouse_down_out(cx.listener(
                |this, _: &MouseDownEvent, _, cx| {
                    this.popover = None;
                    cx.notify();
                },
            ))))
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The `flowEditor` key of the automation `state`.
    #[cfg(automation)]
    pub fn automation_state(&self, cx: &App) -> serde_json::Value {
        let Some(session) = self.session.as_ref().filter(|_| self.open) else {
            return serde_json::json!({ "open": false });
        };
        let doc = session.doc.read(cx);
        let canvas = session.canvas.read(cx);
        let graph = doc.graph();
        let view = canvas.viewport();
        serde_json::json!({
            "open": true,
            "flow": doc.flow().id.as_str(),
            "name": doc.flow().name,
            "rev": doc.flow().rev,
            "mode": format!("{:?}", self.mode),
            "left": format!("{:?}", self.left),
            "saved": match doc.save_state() { SaveState::Saved => "saved".to_owned(), SaveState::Pending => "pending".to_owned(), SaveState::Saving => "saving".to_owned(), SaveState::Failed(err) => format!("failed: {err}") },
            "placed": doc.place().is_some(),
            "scope": doc.scope().iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            "nodes": graph.nodes.iter().map(|node| {
                let screen = canvas.world_to_window(node.at);
                serde_json::json!({
                    "id": node.id.as_str(),
                    "kind": serde_json::to_value(&node.kind).ok().and_then(|kind| kind.get("kind").cloned()),
                    "title": geometry::node_title(&doc.flow().swarms, node),
                    "off": node.off,
                    "at": node.at,
                    "screen": [f32::from(screen.x), f32::from(screen.y)],
                    "size": canvas.node_rect(&node.id).map(|rect| [rect.w * view.zoom, rect.h * view.zoom]),
                })
            }).collect::<Vec<_>>(),
            "wires": graph.wires.iter().map(|wire| serde_json::json!({
                "id": wire.id.as_str(),
                "kind": serde_json::to_value(wire.kind).ok(),
                "from": format!("{}.{}", wire.from.node, wire.from.port),
                "to": format!("{}.{}", wire.to.node, wire.to.port),
                "retry": wire.retry,
                "ask": wire.ask.as_ref().map(|ask| serde_json::json!({ "purpose": ask.purpose, "max": ask.max, "both": ask.both_ways })),
            })).collect::<Vec<_>>(),
            "selection": {
                "nodes": doc.selection().nodes.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
                "wires": doc.selection().wires.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            },
            "problems": doc.problems().map(|problem| serde_json::json!({ "code": problem.code, "message": problem.message, "error": problem.severity == dove_flow::Severity::Error })).collect::<Vec<_>>(),
            "safety_violations": doc.proof().violations.len(),
            "can_make_safe": doc.can_make_safe(),
            "ai_pending": doc.ai().is_some(),
            "zoom": view.zoom,
            "pan": view.pan,
            "can_undo": doc.can_undo(),
            "can_redo": doc.can_redo(),
            "search": self.search.is_some(),
            "menu": self.menu.is_some(),
            "picker": picker::open_key(cx).is_some_and(|key| key.starts_with(MODEL_KEY)),
            "popover": self.popover.is_some(),
            "renaming_title": self.title_rename.is_some(),
            "notice": self.notice.as_ref().map(|text| text.to_string()),
            "palette": self.palette.read(cx).row_centers().into_iter().map(|(id, at)| (id.to_owned(), serde_json::json!(at))).collect::<serde_json::Map<_, _>>(),
            "inspector": session.inspector.read(cx).automation_state(cx),
            "ai": session.ai.read(cx).automation_state(),
            "trying": session.trying.as_ref().map(|trying| trying.read(cx).automation_state(cx)),
        })
    }

    /// Pin anchors in window px, for automation drags (`node.port` keys).
    #[cfg(automation)]
    pub fn port_positions(&self, cx: &App) -> serde_json::Value {
        let Some(session) = &self.session else { return serde_json::Value::Null };
        let doc = session.doc.read(cx);
        let canvas = session.canvas.read(cx);
        let in_team = !doc.scope().is_empty();
        let mut map = serde_json::Map::new();
        for (node, card) in geometry::cards(doc.flow(), doc.graph(), in_team) {
            for slot in &card.ports {
                let at = [node.at[0] + slot.at[0], node.at[1] + slot.at[1]];
                let screen = canvas.world_to_window(at);
                let key = match &slot.wire {
                    Some(wire) => format!("{}.{}#{}", node.id, slot.port.id, wire),
                    None => format!("{}.{}", node.id, slot.port.id),
                };
                map.insert(key, serde_json::json!([f32::from(screen.x), f32::from(screen.y)]));
            }
        }
        serde_json::Value::Object(map)
    }
}

/// A menu's "Change model…": the picker at `at`, once the menu is gone.
fn pick_from_menu(this: WeakEntity<FlowEditor>, node: NodeId, at: Point<Pixels>) -> impl Fn(&mut Window, &mut App) + 'static {
    move |window, cx| {
        let (this, node) = (this.clone(), node.clone());
        window.defer(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| {
                let key = format!("{MODEL_KEY}-{}", node.as_str());
                this.pick_model(node, key, Some(Bounds::new(at, size(px(1.), px(1.)))), window, cx)
            });
        });
    }
}

/// What the flow editor's model selects open the picker as (`-<node>`).
const MODEL_KEY: &str = "flow-model";

/// The picker key of `node`'s model select on its card.
fn card_model_key(node: &str) -> String {
    format!("{MODEL_KEY}-card-{node}")
}

/// Close the model picker a node of the editor opened.
fn close_picker(cx: &mut App) {
    if picker::open_key(cx).is_some_and(|key| key.starts_with(MODEL_KEY)) {
        picker::close(false, cx);
    }
}

/// Set `node`'s model (an agent's keeps its effort apart; a check's judge).
fn set_model(doc: &mut FlowDoc, node: &NodeId, selector: &str, cx: &mut Context<FlowDoc>) {
    let selector = selector.to_owned();
    doc.update_node(
        node,
        None,
        |kind| match kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => agent.model = selector,
            NodeKind::Branch { condition: dove_flow::model::Condition::Judge { model, .. } }
            | NodeKind::LoopUntil { condition: dove_flow::model::Condition::Judge { model, .. }, .. } => *model = selector,
            _ => {}
        },
        cx,
    );
}

/// What the team shown costs about a run (its nodes' share).
fn scope_cost(doc: &FlowDoc) -> f64 {
    let mut flow = doc.flow().clone();
    flow.graph = doc.graph().clone();
    flow.swarms.clear();
    models::run_cost(&flow)
}

/// What the environment check depends on: every node's model, MCP grants,
/// MCP tool and report destinations, by node.
fn environment_signature(flow: &Flow) -> String {
    let graphs = std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph));
    let mut parts = Vec::new();
    for graph in graphs {
        for node in &graph.nodes {
            let part = match &node.kind {
                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                    serde_json::json!([node.id.as_str(), agent.model, agent.effort, agent.tools.mcp])
                }
                NodeKind::McpTool { server, tool, .. } => serde_json::json!([node.id.as_str(), server, tool]),
                NodeKind::ReportToYou(report) => serde_json::json!([node.id.as_str(), report.destinations]),
                _ => continue,
            };
            parts.push(part);
        }
    }
    serde_json::Value::Array(parts).to_string()
}

impl Render for FlowEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        cx.set_global(Current(cx.entity().downgrade()));
        // Let go where nothing takes the drop (outside the editor, the edge itself).
        if self.left_width.dragging() && !cx.has_active_drag() {
            self.left_width.finish();
        }
        let Some(session) = self.session.as_ref() else { return div().into_any_element() };
        let t = tokens(cx);
        let header = self.render_header(session, &t, window, cx);
        let body: AnyElement = match self.mode {
            Mode::Runs => match &session.runs {
                Some(runs) => div().flex_1().min_h_0().bg(t.panel_bg).child(runs.clone()).into_any_element(),
                None => div().flex_1().into_any_element(),
            },
            Mode::Versions => match &session.versions {
                Some(versions) => div().flex_1().min_h_0().bg(t.panel_bg).child(versions.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .bg(t.panel_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("Versions start once the flow is saved.")
                    .into_any_element(),
            },
            Mode::Edit if crate::narrow::Fit::of(window).sidebar_rail => {
                // A narrow window (173386): the panels become drawers on
                // the canvas's sides; the details slide in for a selection.
                let details = Self::details_shown(session, cx);
                let rail_button = |id: &'static str, icon: IconName, which: Left, this: &Self, cx: &mut Context<Self>| {
                    let open = this.drawer == Some(which);
                    let ai = which == Left::Ai;
                    div()
                        .id(id)
                        .size(px(28.))
                        .rounded(px(7.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(if ai {
                            with_alpha(t.purple, 0x2e)
                        } else if open {
                            t.border_default
                        } else {
                            t.surface_subtle
                        })
                        .child(Icon::new(icon).size(px(if ai { 13. } else { 15. })).text_color(if ai { t.purple } else { t.text }))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.drawer = if this.drawer == Some(which) { None } else { Some(which) };
                            this.left = which;
                            cx.notify();
                        }))
                };
                let rail = v_flex()
                    .flex_none()
                    .w(px(ui::RAIL_W))
                    .h_full()
                    .py(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .bg(t.chrome_bg)
                    .child(rail_button("flow-rail-ai", IconName::Sparkles, Left::Ai, self, cx))
                    .child(rail_button("flow-rail-nodes", IconName::Plus, Left::Nodes, self, cx))
                    .child(rail_button("flow-rail-flow", IconName::SlidersHorizontal, Left::Flow, self, cx));
                let width = self.left_width(session, window, cx);
                let left = self.drawer.map(|_| {
                    let panel = self.render_left(session, width, &t, cx);
                    div().absolute().left_0().top_0().bottom_0().shadow(vec![t.drop_shadow(0., 20., 0x80)]).occlude().child(panel)
                });
                let right = details.then(|| {
                    let panel = self.render_right(session, &t, cx);
                    div().absolute().right_0().top_0().bottom_0().shadow(vec![t.drop_shadow(0., 20., 0x80)]).occlude().child(panel)
                });
                let mut area = div().relative().flex_1().min_w_0().h_full().child(session.canvas.clone()).children(left);
                if self.drawer.is_some() {
                    area = self.with_left_edge(area, width, cx);
                }
                h_flex().flex_1().min_h_0().items_start().gap(px(1.)).child(rail).child(area.children(right)).into_any_element()
            }
            Mode::Edit => {
                let width = self.left_width(session, window, cx);
                let left = self.render_left(session, width, &t, cx);
                let right = self.render_right(session, &t, cx);
                let area = h_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .gap(px(1.))
                    .child(left)
                    .child(div().flex_1().min_w_0().h_full().child(session.canvas.clone()))
                    .child(div().flex_none().h_full().child(right));
                self.with_left_edge(area, width, cx).into_any_element()
            }
        };
        let notice = self.notice.as_ref().map(|text| {
            div().absolute().top(px(HEADER_H + 12.)).left_0().right_0().flex().justify_center().child(
                h_flex()
                    .max_w(px(560.))
                    .px(px(14.))
                    .py(px(8.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(t.tooltip_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .shadow(vec![t.drop_shadow(10., 24., 0x80)])
                    .text_size(px(12.5))
                    .text_color(t.text)
                    .child(Icon::new(IconName::Info).size(px(14.)).text_color(t.text_secondary))
                    .child(text.clone()),
            )
        });
        let popover = self.render_popover(&t, window, cx);
        v_flex()
            .id("flow-editor")
            .absolute()
            .left_0()
            .right_0()
            .top(crate::shell::top_bar::HEIGHT + px(1.))
            .bottom(crate::shell::status_bar::HEIGHT + px(1.))
            .gap(px(1.))
            .bg(t.hairline)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key_down))
            .occlude()
            .child(header)
            .child(body)
            .children(notice)
            .children(popover)
            .children(self.search.as_ref().map(|open| open.popover.clone()))
            .children(self.menu.as_ref().map(|(menu, _)| menu_overlay(menu, cx)))
            .into_any_element()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ToolsMenuAction {
    SelectAll { has_mcp_servers: bool },
    ClearAll,
    ToggleAllBuiltins,
    ToggleBuiltin(dove_flow::model::Builtin),
    ToggleAllMcp,
    ToggleMcpServer { server: String, installed: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ToolsMenuState {
    all_builtins: bool,
    all_mcp: bool,
    all_selected: bool,
    any_selected: bool,
    show_mcp_section: bool,
    show_all_mcp_row: bool,
    show_all_builtins_row: bool,
    extra_granted_servers: Vec<String>,
}

fn tools_menu_state(tools: &dove_flow::model::ToolGrants, installed_servers: &[String]) -> ToolsMenuState {
    use dove_flow::model::{Builtin, McpGrants};
    let all_builtins = Builtin::ALL.iter().all(|builtin| tools.builtin.contains(builtin));
    let all_mcp = matches!(tools.mcp, McpGrants::All);
    let extra_granted_servers: Vec<String> = match &tools.mcp {
        McpGrants::All => Vec::new(),
        McpGrants::Some(grants) => {
            grants.keys().filter(|name| !installed_servers.iter().any(|installed| installed == *name)).cloned().collect()
        }
    };
    let any_mcp = match &tools.mcp {
        McpGrants::All => true,
        McpGrants::Some(grants) => !grants.is_empty(),
    };
    let any_selected = !tools.builtin.is_empty() || any_mcp;
    let has_installed_mcp = !installed_servers.is_empty();
    let all_selected = all_builtins && (!has_installed_mcp || all_mcp);
    let show_mcp_section = has_installed_mcp || any_mcp;
    let show_all_mcp_row = has_installed_mcp || all_mcp;
    ToolsMenuState {
        all_builtins,
        all_mcp,
        all_selected,
        any_selected,
        show_mcp_section,
        show_all_mcp_row,
        show_all_builtins_row: show_mcp_section,
        extra_granted_servers,
    }
}

fn apply_tools_menu_action(tools: &mut dove_flow::model::ToolGrants, action: &ToolsMenuAction) {
    use dove_flow::model::{Builtin, McpGrant, McpGrants};
    match action {
        ToolsMenuAction::SelectAll { has_mcp_servers } => {
            tools.builtin = Builtin::ALL.into_iter().collect();
            if *has_mcp_servers {
                tools.mcp = McpGrants::All;
            }
        }
        ToolsMenuAction::ClearAll => {
            tools.builtin.clear();
            tools.mcp = McpGrants::default();
        }
        ToolsMenuAction::ToggleAllBuiltins => {
            let all_builtins = Builtin::ALL.iter().all(|builtin| tools.builtin.contains(builtin));
            if all_builtins {
                tools.builtin.clear();
            } else {
                tools.builtin = Builtin::ALL.into_iter().collect();
            }
        }
        ToolsMenuAction::ToggleBuiltin(builtin) => {
            if !tools.builtin.remove(builtin) {
                tools.builtin.insert(*builtin);
            }
        }
        ToolsMenuAction::ToggleAllMcp => {
            tools.mcp = if matches!(tools.mcp, McpGrants::All) { McpGrants::default() } else { McpGrants::All };
        }
        ToolsMenuAction::ToggleMcpServer { server, installed } => {
            let mut grants = match &tools.mcp {
                McpGrants::All => installed.iter().map(|name| (name.clone(), McpGrant::All)).collect(),
                McpGrants::Some(grants) => grants.clone(),
            };
            if grants.remove(server).is_none() {
                grants.insert(server.clone(), McpGrant::All);
            }
            tools.mcp = McpGrants::Some(grants);
        }
    }
}

/// Derive a clean initial flow name from a Describe-a-flow prompt: up to five
/// words, capitalized, with trailing punctuation removed.
fn flow_name_from_prompt(prompt: &str) -> String {
    let raw = prompt.split_whitespace().take(5).collect::<Vec<_>>().join(" ");
    let trimmed = raw.trim_end_matches([',', '.', ';', ':', '!', '?', '-', '—', '–']).trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "New flow".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_flow::model::{Builtin, McpGrant, McpGrants, ToolGrants};

    use super::{ToolsMenuAction, apply_tools_menu_action, flow_name_from_prompt, tools_menu_state};

    #[test]
    fn flow_name_from_prompt_strips_trailing_punctuation_and_capitalizes() {
        assert_eq!(
            flow_name_from_prompt("plan, two workers in parallel, then a reviewer, then run the tests"),
            "Plan, two workers in parallel"
        );
        assert_eq!(flow_name_from_prompt("   "), "New flow");
    }

    #[test]
    fn tools_menu_select_all_clear_all_and_all_builtins() {
        let installed = vec!["atuin".to_owned(), "windbg".to_owned()];
        let mut tools = ToolGrants::default();

        let state = tools_menu_state(&tools, &installed);
        assert!(!state.all_selected);
        assert!(!state.any_selected);
        assert!(state.show_mcp_section);
        assert!(state.show_all_builtins_row);

        apply_tools_menu_action(&mut tools, &ToolsMenuAction::SelectAll { has_mcp_servers: true });
        assert_eq!(tools.builtin, Builtin::ALL.into_iter().collect());
        assert_eq!(tools.mcp, McpGrants::All);

        let state = tools_menu_state(&tools, &installed);
        assert!(state.all_selected);
        assert!(state.any_selected);
        assert!(state.all_builtins);
        assert!(state.all_mcp);

        // ToggleAllBuiltins clears only built-ins, leaving MCP intact.
        apply_tools_menu_action(&mut tools, &ToolsMenuAction::ToggleAllBuiltins);
        assert!(tools.builtin.is_empty());
        assert_eq!(tools.mcp, McpGrants::All);

        // ToggleAllBuiltins again restores all built-ins.
        apply_tools_menu_action(&mut tools, &ToolsMenuAction::ToggleAllBuiltins);
        assert_eq!(tools.builtin, Builtin::ALL.into_iter().collect());

        // ClearAll wipes both built-ins and MCP grants.
        apply_tools_menu_action(&mut tools, &ToolsMenuAction::ClearAll);
        assert!(tools.builtin.is_empty());
        assert_eq!(tools.mcp, McpGrants::default());
    }

    #[test]
    fn tools_menu_without_mcp_servers_hides_redundant_all_builtins_and_keeps_mcp_empty() {
        let mut tools = ToolGrants::default();
        let state = tools_menu_state(&tools, &[]);
        assert!(!state.show_mcp_section);
        assert!(!state.show_all_builtins_row);

        apply_tools_menu_action(&mut tools, &ToolsMenuAction::SelectAll { has_mcp_servers: false });
        assert_eq!(tools.builtin, Builtin::ALL.into_iter().collect());
        assert_eq!(tools.mcp, McpGrants::default());

        let state = tools_menu_state(&tools, &[]);
        assert!(state.all_selected);
        assert!(state.any_selected);
    }

    #[test]
    fn tools_menu_exposes_and_removes_uninstalled_granted_mcp_servers() {
        let installed = vec!["atuin".to_owned(), "windbg".to_owned()];
        let mut tools =
            ToolGrants { builtin: Builtin::ALL.into_iter().collect(), mcp: McpGrants::Some([("ida".to_owned(), McpGrant::All)].into()) };

        let state = tools_menu_state(&tools, &installed);
        assert_eq!(state.extra_granted_servers, vec!["ida".to_owned()]);
        assert!(!state.all_selected);
        assert!(state.any_selected);

        apply_tools_menu_action(&mut tools, &ToolsMenuAction::ToggleMcpServer { server: "ida".to_owned(), installed: installed.clone() });
        assert_eq!(tools.mcp, McpGrants::default());
    }
}
