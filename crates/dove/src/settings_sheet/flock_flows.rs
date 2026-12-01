//! Settings › Models & roles, Advanced (`flock-flow-basic-templates.png`,
//! left, 2 and 3): the user's Flock flows (thumbnail, name, the projects
//! that use it, summary, agents and budget, Edit), New flow (the "Start a
//! flow" [`TemplatePicker`]: a template, blank, or an imported
//! `.dove-flow`), and which flow each project uses, with the default for
//! other projects. With no flows yet the card offers "Build a flow".
//!
//! Everything is read from and written to the [`FlowStore`] under the agent
//! directory (`flows/*.dove-flow`, `flows/index.json`) off the UI thread;
//! the card reads it again after every change. Edit and a new flow ask the
//! workspace to open the flow editor ([`FlockFlowsEvent::Edit`]).

pub mod picker;
pub mod thumb;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_flow::{
    BUILTIN_ID,
    model::{Flow, FlowId, Graph, NodeKind},
    store::{FlowStore, FlowSummary, Index, project_key},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use picker::{TemplatePicker, TemplatePickerEvent};

use super::surface;
use crate::{
    chrome::confirm::Confirm,
    projects::{avatar, model as projects},
    settings::Settings,
    theme::{Tokens, tokens},
};

// Sizes from the design (3000 px wide at 2×, read in logical px).
const ROW_PAD: f32 = 10.;
const ROW_GAP: f32 = 12.;
const ROW_RADIUS: f32 = 9.;
const THUMB: [f32; 2] = [96., 54.];
const THUMB_RADIUS: f32 = 6.;
const NEW_HEIGHT: f32 = 38.;
const EMPTY_HEIGHT: f32 = 126.;
const PROJECT_ROW: f32 = 40.;
const PROJECT_TILE: f32 = 20.;
const SELECT_WIDTH: f32 = 240.;
const SELECT_HEIGHT: f32 = 27.;
/// Projects listed beside the mapped and open ones.
const MAX_PROJECTS: usize = 8;

/// "4 agents", "7 agents · 2 swarms": a flow's agent nodes (each placed
/// swarm's included) and swarms.
pub fn counts(flow: &Flow) -> String {
    let agents = |graph: &Graph| graph.nodes.iter().filter(|node| node.kind.agent().is_some()).count();
    let mut total = agents(&flow.graph);
    let mut swarms = 0;
    for node in &flow.graph.nodes {
        if let NodeKind::Swarm { swarm } = &node.kind {
            swarms += 1;
            total += flow.swarms.get(swarm).map_or(0, |swarm| agents(&swarm.graph));
        }
    }
    let mut text = plural(total, "agent");
    if swarms > 0 {
        text.push_str(" · ");
        text.push_str(&plural(swarms, "swarm"));
    }
    text
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// "9 agents · $25 a run", "3 agents · no budget".
fn meta(summary: &FlowSummary) -> String {
    let mut text = plural(summary.agents, "agent");
    if summary.swarms > 0 {
        text.push_str(&format!(" · {}", plural(summary.swarms, "swarm")));
    }
    match summary.budget {
        Some(budget) => text.push_str(&format!(" · {} a run", crate::agents::usd(budget))),
        None => text.push_str(" · no budget"),
    }
    text
}

pub enum FlockFlowsEvent {
    /// Open the flow editor on this flow.
    Edit(FlowId),
}

/// One saved flow as the card lists it.
struct FlowRow {
    id: FlowId,
    name: SharedString,
    line: SharedString,
    meta: SharedString,
    /// Structural errors: it can't be given to a project.
    errors: usize,
    graph: Arc<Graph>,
    /// "runs on PR comments while dove is open".
    triggers: Option<SharedString>,
    /// It has an On prompt: a chat can run it (else it is triggers only).
    chat: bool,
    /// The file doesn't open: why ("Couldn't open · …"); the row offers
    /// Reveal file and Delete only.
    unavailable: Option<SharedString>,
    path: PathBuf,
}

/// A project in the mapping.
#[derive(Clone)]
struct ProjectRow {
    key: String,
    name: SharedString,
    initials: SharedString,
    hue: usize,
}

struct Loaded {
    agent_dir: PathBuf,
    flows: Vec<FlowRow>,
    index: Index,
    projects: Vec<ProjectRow>,
    /// The shown project's key.
    current: Option<String>,
}

/// Read the flows, the index and the projects' keys (git calls: off the UI thread).
fn load(agent_dir: PathBuf, paths: Vec<PathBuf>, current: Option<PathBuf>) -> Loaded {
    let store = FlowStore::open(&agent_dir);
    let flows = store
        .list()
        .into_iter()
        .map(|summary| {
            let flow = store.load(&summary.id).ok();
            // F02: a chat needs an On prompt; without one the flow is triggers only.
            let chat = flow.as_ref().is_none_or(|flow| dove_flow::validate::chat_problem(flow).is_none());
            let graph = flow.map(|flow| flow.graph).unwrap_or_default();
            let triggers = thumb::trigger_words(&graph);
            FlowRow {
                name: if summary.name.is_empty() { summary.id.to_string().into() } else { summary.name.clone().into() },
                // The flow's summary, else `store::describe` (its agents level by level).
                line: summary.summary.clone().into(),
                meta: meta(&summary).into(),
                errors: summary.errors,
                triggers: (!triggers.is_empty())
                    .then(|| format!("Runs on {} while dove is open", triggers.join(", ")).into()),
                chat,
                unavailable: summary.unavailable.as_ref().map(|err| format!("Couldn't open · {err}").into()),
                path: summary.path.clone(),
                graph: Arc::new(graph),
                id: summary.id,
            }
        })
        .collect();
    let index = store.index();
    let mut projects: Vec<ProjectRow> = Vec::new();
    let mut add = |key: String, name: String| {
        if !projects.iter().any(|project| project.key == key) {
            projects.push(ProjectRow {
                initials: projects::initials(&name).into(),
                hue: projects::hue(&name, 8),
                name: name.into(),
                key,
            });
        }
    };
    let name_of = |path: &Path| path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned());
    let current_key = current.as_deref().map(project_key);
    for path in &paths {
        add(project_key(path), name_of(path));
    }
    for key in index.projects.keys() {
        let name = key.rsplit('/').find(|part| !part.is_empty()).unwrap_or(key).to_owned();
        add(key.clone(), name);
    }
    // Mapped and open projects always; recent ones up to the cap.
    let keep = paths.len().min(MAX_PROJECTS).max(index.projects.len());
    let mapped = |project: &ProjectRow| index.projects.contains_key(&project.key) || current_key.as_deref() == Some(&project.key);
    let mut kept = 0;
    projects.retain(|project| {
        kept += 1;
        kept <= keep || mapped(project)
    });
    Loaded { agent_dir, flows, index, projects, current: current_key }
}

/// The projects to list: the open ones, then the recent ones.
fn project_paths() -> (Vec<PathBuf>, Option<PathBuf>) {
    let settings = Settings::load().projects;
    let mut paths: Vec<PathBuf> = settings.open.clone();
    for recent in &settings.recent {
        if paths.len() >= MAX_PROJECTS {
            break;
        }
        if !paths.iter().any(|open| projects::same_path(open, &recent.path)) {
            paths.push(recent.path.clone());
        }
    }
    (paths, settings.active)
}

/// What a project row's select can say.
#[derive(Clone, PartialEq)]
enum Pick {
    /// No mapping: the flow for other projects.
    Unmapped,
    Flow(FlowId),
}

pub struct FlockFlows {
    loaded: Option<Loaded>,
    loading: bool,
    error: Option<SharedString>,
    picker: Option<(Entity<TemplatePicker>, Subscription)>,
    generation: u64,
    load_task: Option<Task<()>>,
}

impl EventEmitter<FlockFlowsEvent> for FlockFlows {}

impl FlockFlows {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self { loaded: None, loading: true, error: None, picker: None, generation: 0, load_task: None }
    }

    /// Whether the user has any flow, or a project or the default uses one
    /// (the Models page opens on Advanced then). `None` until read.
    pub fn in_use(&self) -> Option<bool> {
        let loaded = self.loaded.as_ref()?;
        Some(!loaded.flows.is_empty() || loaded.index.default.is_some() || !loaded.index.projects.is_empty())
    }

    /// Read the flows and the mapping again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            self.loading = false;
            self.error = Some("Flock has no configuration directory.".into());
            cx.notify();
            return;
        };
        let (paths, active) = project_paths();
        let current = crate::settings_sheet::project_root(cx).or(active);
        let work = cx.background_executor().spawn(async move { load(agent_dir, paths, current) });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let loaded = work.await;
            let _ = this.update(cx, |this, cx| {
                this.load_task = None;
                if this.loading {
                    this.generation += 1;
                }
                this.loading = false;
                this.loaded = Some(loaded);
                cx.notify();
            });
        }));
    }

    /// Esc: close the template picker. `false` when it wasn't open.
    pub fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.picker.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            cx.notify();
        }
    }

    /// Run `work` on the store off the UI thread, then read everything again.
    fn change(
        &mut self,
        work: impl FnOnce(&FlowStore) -> Result<Option<FlowId>, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(agent_dir) = self.loaded.as_ref().map(|loaded| loaded.agent_dir.clone()) else { return };
        let work = cx.background_executor().spawn(async move { work(&FlowStore::open(&agent_dir)) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(edit) => {
                        this.error = None;
                        if let Some(id) = edit {
                            cx.emit(FlockFlowsEvent::Edit(id));
                        }
                    }
                    Err(err) => this.error = Some(format!("The change wasn't saved: {err}").into()),
                }
                this.reload(cx);
                // The composer's chips and the triggers follow.
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
            });
        })
        .detach();
    }

    fn set_project(&mut self, key: String, pick: Pick, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            // The select shows it at once; the list follows when read again.
            match &pick {
                Pick::Unmapped => loaded.index.projects.remove(&key),
                Pick::Flow(id) => loaded.index.projects.insert(key.clone(), id.clone()),
            };
            cx.notify();
        }
        self.change(
            move |store| {
                let flow = match &pick {
                    Pick::Unmapped => None,
                    Pick::Flow(id) => Some(id),
                };
                store.set_project(&key, flow).map(|()| None).map_err(|err| err.to_string())
            },
            cx,
        );
    }

    fn set_default(&mut self, flow: Option<FlowId>, cx: &mut Context<Self>) {
        if let Some(loaded) = &mut self.loaded {
            loaded.index.default = flow.clone();
            cx.notify();
        }
        self.change(move |store| store.set_default(flow.as_ref()).map(|()| None).map_err(|err| err.to_string()), cx);
    }

    /// Open "Start a flow".
    pub fn new_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_some() {
            return;
        }
        let picker = cx.new(|cx| TemplatePicker::new(None, window, cx));
        let subscription = cx.subscribe(&picker, |this, _, event: &TemplatePickerEvent, cx| {
            this.picker = None;
            match event {
                TemplatePickerEvent::Picked { flow, .. } => {
                    let flow = flow.clone();
                    this.change(move |store| store.create(flow).map(|flow| Some(flow.id)).map_err(|err| err.to_string()), cx);
                }
                TemplatePickerEvent::Imported { path } => {
                    let path = path.clone();
                    this.change(move |store| store.import(&path).map(|_| None).map_err(|err| err.to_string()), cx);
                }
                TemplatePickerEvent::Cancelled => {}
            }
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    fn export(&mut self, id: FlowId, name: SharedString, cx: &mut Context<Self>) {
        let Some(agent_dir) = self.loaded.as_ref().map(|loaded| loaded.agent_dir.clone()) else { return };
        let home = dirs_home();
        let suggested = format!("{}.{}", name, dove_flow::EXTENSION);
        let picked = cx.prompt_for_new_path(&home, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else { return };
            let result = cx
                .background_executor()
                .spawn(async move { FlowStore::open(&agent_dir).export(&id, &path).map_err(|err| err.to_string()) })
                .await;
            if let Err(err) = result {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(format!("The flow wasn't exported: {err}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn delete(&mut self, id: FlowId, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let answer = Confirm::new(format!("Delete ‘{name}’?"))
            .detail("Projects that use it go back to the flow for other projects. It stays in the flows' trash for 30 days.")
            .danger("Delete flow")
            .cancel("Cancel")
            .ask(window, cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Some(0) {
                let _ = this.update(cx, |this, cx| {
                    this.change(move |store| store.delete(&id).map(|()| None).map_err(|err| err.to_string()), cx);
                });
            }
        })
        .detach();
    }

    // Drawing.

    /// The flows a select offers: name, id, errors.
    fn flow_items(loaded: &Loaded) -> Vec<(SharedString, FlowId, usize)> {
        loaded
            .flows
            .iter()
            .filter(|flow| flow.unavailable.is_none())
            .map(|flow| (flow.name.clone(), flow.id.clone(), flow.errors))
            .collect()
    }

    fn render_row(&self, ix: usize, loaded: &Loaded, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let row = &loaded.flows[ix];
        let current = loaded
            .current
            .as_ref()
            .and_then(|key| loaded.index.projects.get(key))
            .or(loaded.index.default.as_ref())
            .is_some_and(|id| *id == row.id);
        let mut users: Vec<SharedString> = loaded
            .projects
            .iter()
            .filter(|project| loaded.index.projects.get(&project.key) == Some(&row.id))
            .map(|project| project.name.clone())
            .collect();
        if loaded.index.default.as_ref() == Some(&row.id) {
            users.push("other projects".into());
        }
        if let Some(reason) = row.unavailable.clone() {
            return self.render_unavailable(ix, row, reason, t, cx);
        }
        let id = row.id.clone();
        let edit = surface::row_button(("flow-edit", ix), "Edit", t)
            .px(px(16.))
            .py(px(5.))
            .text_size(px(13.))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(FlockFlowsEvent::Edit(id.clone()))));
        let problems = (row.errors > 0).then(|| {
            div()
                .flex_none()
                .text_size(px(11.5))
                .text_color(t.warning)
                .child(format!("· {}", plural(row.errors, "problem")))
        });
        let weak = cx.weak_entity();
        let (menu_id, menu_name) = (row.id.clone(), row.name.clone());
        let hover = t.hover_bg.opacity(0.5);
        h_flex()
            .id(("flow-row", ix))
            .w_full()
            .p(px(ROW_PAD))
            .pr(px(14.))
            .gap(px(14.))
            .rounded(px(ROW_RADIUS))
            .border_1()
            .map(|this| {
                if current {
                    this.border_color(t.accent_border).bg(t.accent_tint)
                } else {
                    this.border_color(t.border).hover(move |style| style.bg(hover))
                }
            })
            .context_menu(move |menu, _, _| {
                let (edit_weak, export_weak, delete_weak) = (weak.clone(), weak.clone(), weak.clone());
                let (edit_id, export_id, delete_id) = (menu_id.clone(), menu_id.clone(), menu_id.clone());
                let (export_name, delete_name) = (menu_name.clone(), menu_name.clone());
                menu.item(PopupMenuItem::new("Edit").on_click(move |_, _, cx| {
                    let _ = edit_weak.update(cx, |_, cx| cx.emit(FlockFlowsEvent::Edit(edit_id.clone())));
                }))
                .item(PopupMenuItem::new("Export…").on_click(move |_, _, cx| {
                    let _ = export_weak.update(cx, |this, cx| this.export(export_id.clone(), export_name.clone(), cx));
                }))
                .separator()
                .item(PopupMenuItem::new("Delete flow").on_click(move |_, window, cx| {
                    let _ = delete_weak.update(cx, |this, cx| this.delete(delete_id.clone(), delete_name.clone(), window, cx));
                }))
            })
            .child(
                div()
                    .flex_none()
                    .w(px(THUMB[0]))
                    .h(px(THUMB[1]))
                    .rounded(px(THUMB_RADIUS))
                    .bg(thumb::tile_color(t))
                    .overflow_hidden()
                    .child(thumb::thumbnail(row.graph.clone(), thumb::ThumbStyle::ROW, t)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_none()
                                    .mr(px(2.))
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(row.name.clone()),
                            )
                            .children(users.into_iter().map(|user| pill(user, t))),
                    )
                    .child(div().truncate().text_size(px(12.5)).text_color(t.text_muted).child(row.line.clone()))
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(row.meta.clone()))
                            .children(problems)
                            .children(row.triggers.clone().map(|triggers| {
                                div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!("· {triggers}"))
                            })),
                    ),
            )
            .child(edit)
            .into_any_element()
    }

    /// A flow file that doesn't open: its name, why, Reveal file and Delete.
    fn render_unavailable(&self, ix: usize, row: &FlowRow, reason: SharedString, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let path = row.path.clone();
        let (id, name) = (row.id.clone(), row.name.clone());
        let reveal = surface::row_button(("flow-reveal", ix), "Reveal file", t)
            .px(px(12.))
            .py(px(5.))
            .text_size(px(13.))
            .on_click(move |_, _, cx| cx.reveal_path(&path));
        let delete = surface::row_button(("flow-delete", ix), "Delete", t)
            .px(px(12.))
            .py(px(5.))
            .text_size(px(13.))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.delete(id.clone(), name.clone(), window, cx)));
        h_flex()
            .id(("flow-row", ix))
            .w_full()
            .p(px(ROW_PAD))
            .pr(px(14.))
            .gap(px(14.))
            .rounded(px(ROW_RADIUS))
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .flex_none()
                    .w(px(THUMB[0]))
                    .h(px(THUMB[1]))
                    .rounded(px(THUMB_RADIUS))
                    .bg(thumb::tile_color(t))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(IconName::TriangleAlert).size(px(18.)).text_color(t.warning)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().truncate().text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(row.name.clone()))
                    .child(div().truncate().text_size(px(12.5)).text_color(t.warning).child(reason))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(crate::panes::home_relative(&row.path).to_string()),
                    ),
            )
            .child(reveal)
            .child(delete)
            .into_any_element()
    }

    fn render_new(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.accent_tint;
        h_flex()
            .id("flow-new")
            .w_full()
            .h(px(NEW_HEIGHT))
            .px(px(16.))
            .gap(px(9.))
            .rounded(px(ROW_RADIUS))
            .border_1()
            .border_dashed()
            .border_color(t.line_number)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.new_flow(window, cx)))
            .child(Icon::new(IconName::Plus).size(px(14.)).text_color(t.accent))
            .child(div().text_size(px(13.5)).text_color(t.accent).child("New flow"))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child("blank, from a template, or import a .dove-flow file"),
            )
            .into_any_element()
    }

    fn render_empty(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.accent_tint;
        v_flex()
            .id("flow-build")
            .w_full()
            .h(px(EMPTY_HEIGHT))
            .items_center()
            .justify_center()
            .gap(px(4.))
            .rounded(px(ROW_RADIUS))
            .border_1()
            .border_dashed()
            .border_color(t.line_number)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.new_flow(window, cx)))
            .child(Icon::new(IconName::Plus).size(px(20.)).text_color(t.accent))
            .child(div().mt(px(8.)).text_size(px(14.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Build a flow"))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(t.text_muted)
                    .child("Wire up your own team of agents, or start from a template."),
            )
            .child(div().text_size(px(12.)).text_color(t.line_number).child("Until then Flock uses the basic roles."))
            .into_any_element()
    }

    /// A project's (or other projects') select.
    fn select(
        &self,
        id: impl Into<ElementId>,
        label: SharedString,
        muted: bool,
        options: Vec<(SharedString, Option<FlowId>, usize, bool)>,
        on_pick: impl Fn(&mut Self, Option<FlowId>, &mut Context<Self>) + Clone + 'static,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.weak_entity();
        Button::new(id)
            .ghost()
            .tab_stop(false)
            .flex_none()
            .w(px(SELECT_WIDTH))
            .h(px(SELECT_HEIGHT))
            .px(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_left()
                            .text_size(px(13.))
                            .text_color(if muted { t.text_muted } else { t.text })
                            .child(label),
                    )
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted).flex_none()),
            )
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                menu = menu.min_w(px(SELECT_WIDTH)).max_h(px(320.)).scrollable(true);
                for (label, value, errors, checked) in &options {
                    let (weak, value, on_pick) = (weak.clone(), value.clone(), on_pick.clone());
                    let label: SharedString =
                        if *errors > 0 { format!("{label} · {}", plural(*errors, "problem")).into() } else { label.clone() };
                    menu = menu.item(PopupMenuItem::new(label).checked(*checked).disabled(*errors > 0).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| on_pick(this, value.clone(), cx));
                    }));
                }
                menu
            })
            .into_any_element()
    }

    fn render_mapping(&self, loaded: &Loaded, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let flows = Self::flow_items(loaded);
        let name_of = |id: &FlowId| -> SharedString {
            if id.as_str() == BUILTIN_ID {
                return "Flock (default)".into();
            }
            flows.iter().find(|(_, flow, _)| flow == id).map_or_else(|| "A deleted flow".into(), |(name, ..)| name.clone())
        };
        let builtin = FlowId::new(BUILTIN_ID);
        let note = |flow: Option<&FlowId>| -> Option<SharedString> {
            triggers_only(&loaded.flows, loaded.index.default.as_ref(), flow).map(|fallback| {
                SharedString::from(format!("triggers only · chats use {fallback}"))
            })
        };
        let name_column = |name: SharedString, muted: bool, note: Option<SharedString>| {
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(px(13.5)).text_color(if muted { t.text_muted } else { t.text }).child(name))
                .children(note.map(|note| div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(note)))
        };
        let mut rows = v_flex().w_full();
        for (ix, project) in loaded.projects.iter().enumerate() {
            let mapped = loaded.index.projects.get(&project.key);
            let (label, muted) = match mapped {
                Some(id) => (name_of(id), false),
                None => ("Same as other projects".into(), true),
            };
            let mut options = vec![("Same as other projects".into(), None, 0, mapped.is_none())];
            options.push(("Flock (default)".into(), Some(builtin.clone()), 0, mapped == Some(&builtin)));
            options.extend(flows.iter().map(|(name, id, errors)| (name.clone(), Some(id.clone()), *errors, mapped == Some(id))));
            let key = project.key.clone();
            let select = self.select(
                ("flow-project", ix),
                label,
                muted,
                options,
                move |this, flow, cx| this.set_project(key.clone(), flow.map_or(Pick::Unmapped, Pick::Flow), cx),
                t,
                cx,
            );
            rows = rows.child(
                h_flex()
                    .w_full()
                    .h(px(PROJECT_ROW))
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(t.border)
                    .child(avatar::letters(&project.initials, t.avatars[project.hue % t.avatars.len()], PROJECT_TILE, t))
                    .child(name_column(project.name.clone(), false, note(mapped.or(loaded.index.default.as_ref()))))
                    .child(select),
            );
        }
        let default = loaded.index.default.as_ref();
        let mut options = vec![("Flock (default)".into(), None, 0, default.is_none())];
        options.extend(flows.iter().map(|(name, id, errors)| (name.clone(), Some(id.clone()), *errors, default == Some(id))));
        let label = default.map_or_else(|| "Flock (default)".into(), name_of);
        let select = self.select("flow-default", label, false, options, |this, flow, cx| this.set_default(flow, cx), t, cx);
        rows = rows.child(
            h_flex()
                .w_full()
                .h(px(PROJECT_ROW))
                .gap(px(10.))
                .child(name_column("Other projects".into(), true, note(default)))
                .child(select),
        );
        v_flex()
            .w_full()
            .mt(px(22.))
            .child(div().mb(px(6.)).text_size(px(13.5)).text_color(t.text_muted).child("Which flow each project uses"))
            .child(rows)
            .into_any_element()
    }
}

/// When `flow` (a project's, or the one for other projects) has no On
/// prompt: the flow its chats run instead (`default` when it has one, else
/// the built-in), by name.
fn triggers_only(flows: &[FlowRow], default: Option<&FlowId>, flow: Option<&FlowId>) -> Option<SharedString> {
    let row = |id: &FlowId| flows.iter().find(|row| row.id == *id);
    let flow = row(flow?)?;
    if flow.chat {
        return None;
    }
    Some(match default.and_then(row).filter(|default| default.chat) {
        Some(default) => default.name.clone(),
        None => "Flock (default)".into(),
    })
}

/// A "used by" pill after a flow's name.
fn pill(text: SharedString, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(9.))
        .py(px(1.))
        .rounded_full()
        .bg(t.hover_bg)
        .text_size(px(11.5))
        .text_color(t.text_secondary)
        .child(text)
}

/// Where Export… starts: the user's home.
fn dirs_home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

impl Render for FlockFlows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let body = v_flex().w_full();
        if self.loading {
            return body.child(super::page_status("Reading your flows…", true, &t)).into_any_element();
        }
        let picker = self.picker.as_ref().map(|(picker, _)| picker.clone());
        let error = self.error.clone().map(|error| div().pb(px(10.)).text_size(t.row_size).text_color(t.danger).child(error));
        let Some(loaded) = self.loaded.take() else {
            return body.children(error).into_any_element();
        };
        let body = if loaded.flows.is_empty() {
            body.children(error).child(self.render_empty(&t, cx))
        } else {
            let mut index = 0;
            let mut list = v_flex().w_full().gap(px(ROW_GAP));
            for ix in 0..loaded.flows.len() {
                let row = self.render_row(ix, &loaded, &t, cx);
                list = list.child(surface::enter(row, "flows-enter", self.generation, &mut index, cx));
            }
            list = list.child(self.render_new(&t, cx));
            body.children(error)
                .child(list)
                .child(self.render_mapping(&loaded, &t, cx))
                .child(
                    div()
                        .mt(px(14.))
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child("A chat can also switch flows from the composer’s flow chip, just for that chat."),
                )
        };
        self.loaded = Some(loaded);
        body.children(picker).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn fixture(name: &str) -> Flow {
        let text = match name {
            "research-build" => include_str!("../../../dove-flow/tests/fixtures/research-build.dove-flow"),
            "reverse-engineering" => include_str!("../../../dove-flow/tests/fixtures/reverse-engineering.dove-flow"),
            _ => include_str!("../../../dove-flow/tests/fixtures/default.dove-flow"),
        };
        dove_flow::parse(text).unwrap()
    }

    #[test]
    fn counts_include_each_placed_swarms_agents() {
        assert_eq!(counts(&fixture("research-build")), "7 agents · 2 swarms");
        assert_eq!(counts(&fixture("default")), "4 agents");
    }

    #[test]
    fn the_meta_line_reads_as_the_design() {
        let summary = |agents, swarms, budget| FlowSummary {
            id: FlowId::new("x"),
            name: "X".into(),
            summary: String::new(),
            agents,
            swarms,
            budget,
            rev: 1,
            path: PathBuf::new(),
            errors: 0,
            unavailable: None,
        };
        assert_eq!(meta(&summary(9, 0, Some(25.))), "9 agents · $25 a run");
        assert_eq!(meta(&summary(1, 0, None)), "1 agent · no budget");
        assert_eq!(meta(&summary(7, 2, Some(10.))), "7 agents · 2 swarms · $10 a run");
    }

    #[test]
    fn a_triggers_only_mapping_names_what_chats_run_instead() {
        let row = |id: &str, name: &str, chat: bool| FlowRow {
            id: FlowId::new(id),
            name: SharedString::from(name.to_owned()),
            line: SharedString::default(),
            meta: SharedString::default(),
            errors: 0,
            graph: Arc::new(Graph::default()),
            triggers: None,
            chat,
            unavailable: None,
            path: PathBuf::new(),
        };
        let flows = [row("pr", "PR reviewer", false), row("p", "Personal", true)];
        let id = |id: &str| FlowId::new(id);
        assert_eq!(triggers_only(&flows, Some(&id("p")), Some(&id("pr"))).as_deref(), Some("Personal"));
        assert_eq!(triggers_only(&flows, None, Some(&id("pr"))).as_deref(), Some("Flock (default)"));
        assert_eq!(triggers_only(&flows, Some(&id("pr")), Some(&id("pr"))).as_deref(), Some("Flock (default)"));
        assert_eq!(triggers_only(&flows, None, Some(&id("p"))), None);
        assert_eq!(triggers_only(&flows, None, None), None);
    }
}
