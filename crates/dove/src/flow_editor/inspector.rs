//! The right panel (135464, 137464, 141904): what the selection is and does.
//!
//! - One node: its head (the kind's tile, the name, the colours), then its
//!   kind's sections. An agent: Model (the select and Low / Med / High),
//!   Instructions, What it gets (each wire into it, "Add an input", the
//!   conversation and project files switches, the note), Can ask, Can use,
//!   Returns. A check: its model and question. The others: their few fields.
//! - Inside a team, or a team node: the team (141904): How it works,
//!   Members, Members get, Limits, Reuse.
//! - Nothing: "This flow" (137464): the models it runs on and what a run
//!   costs about (before → after while Build with AI's change waits), and
//!   who can ask whom.
//!
//! Every field writes through the [`FlowDoc`] as it changes (typing in one
//! field is one undo step); fields follow the doc when it changes under
//! them (undo, Build with AI) unless they have the keys.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use dove_agents::native::{self, McpServerTools, McpToolInfo};
use dove_flow::model::{
    AgentNode, AskAnswers, Builtin, CommitMessage, Condition, Effort, Flow, GuardRef, McpGrant, McpGrants, MergeMode, NoAnswer, Node,
    NodeColor, NodeId, NodeKind, PinType, PortId, PrCommentFilter, ReportNode, ReportWhen, Returns, Schedule, Swarm, SwarmId, TalkMode,
    ToolGrants, Wire, WireId, WireKind,
};
use dove_flow::ports;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value as Json};

use crate::kit::Control as _;

use super::{
    doc::{DocEvent, FlowDoc, Selection},
    edit::{self, Edit},
    geometry, models,
    node_card::{self, hue},
    report_sheet, teams,
    tools_sheet::{self, ToolsSheet},
    ui::{self, RIGHT_W, TABS_H},
};
use crate::{
    guards::GuardLibrary,
    theme::{Tokens, tokens, with_alpha},
};

/// The colours a node can wear, in the design's order.
const COLORS: [NodeColor; 6] = [NodeColor::Teal, NodeColor::Indigo, NodeColor::Pink, NodeColor::Orange, NodeColor::Blue, NodeColor::Grey];

#[derive(Clone, Debug)]
pub enum InspectorEvent {
    /// A model select clicked: pick `node`'s model, from under `anchor`.
    PickModel {
        node: NodeId,
        anchor: Bounds<Pixels>,
    },
    /// "+ Tool": the tools menu for `node` at `at`.
    Tools {
        node: NodeId,
        at: Point<Pixels>,
    },
    /// "Add an input": what can feed `node`, at `at`.
    AddInput {
        node: NodeId,
        at: Point<Pixels>,
    },
    /// "+ Can ask": pick another agent/team that `node` can ask, at `at`.
    AddAsk {
        node: NodeId,
        at: Point<Pixels>,
    },
    /// "+ Can talk": pick another agent/team (or self for copies) `node` can talk with, at `at`.
    AddTalk {
        node: NodeId,
        at: Point<Pixels>,
    },
    /// Click an existing ask/talk row to open its wire popover at `at`.
    EditWire {
        wire: WireId,
        at: Point<Pixels>,
    },
    /// "Add MCP server…": Settings › Tools and MCP servers.
    OpenMcpSettings,
    Notice(SharedString),
}

/// The project's MCP servers and their tools, loaded once when first needed.
pub(super) enum Mcp {
    Idle,
    Loading,
    Ready(Vec<McpServerTools>),
    Failed(SharedString),
}

impl Mcp {
    pub(super) fn servers(&self) -> &[McpServerTools] {
        match self {
            Mcp::Ready(servers) => servers,
            _ => &[],
        }
    }

    pub(super) fn tools(&self, server: &str) -> &[McpToolInfo] {
        self.servers().iter().find(|known| known.server == server).map_or(&[][..], |known| known.tools.as_slice())
    }

    pub(super) fn tool(&self, server: &str, tool: &str) -> Option<&McpToolInfo> {
        self.tools(server).iter().find(|known| known.name == tool)
    }
}

const CONDITIONS: [&str; 4] = ["Passed", "Contains text", "Field equals", "AI question"];

fn condition_index(condition: &Condition) -> usize {
    match condition {
        Condition::Passed => 0,
        Condition::Contains { .. } => 1,
        Condition::Field { .. } => 2,
        Condition::Judge { .. } => 3,
    }
}

fn new_condition(ix: usize) -> Condition {
    match ix {
        0 => Condition::Passed,
        1 => Condition::Contains { text: String::new() },
        2 => Condition::Field { path: String::new(), equals: Json::Bool(true) },
        _ => Condition::Judge { question: String::new(), model: String::new() },
    }
}

pub(super) fn json_text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

pub(super) fn condition_field_text(value: &Json) -> String {
    match value {
        Json::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(super) fn json_value(text: &str, ty: Option<&str>) -> Json {
    if ty == Some("string") {
        return Json::String(text.to_owned());
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Json::String(String::new());
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| Json::String(text.to_owned()))
}

pub(super) fn schema_props(tool: Option<&McpToolInfo>) -> Vec<(String, Option<String>)> {
    let Some(props) = tool.and_then(|tool| tool.schema.as_ref()).and_then(|schema| schema.get("properties")).and_then(Json::as_object)
    else {
        return Vec::new();
    };
    props.iter().map(|(key, value)| (key.clone(), value.get("type").and_then(Json::as_str).map(str::to_owned))).collect()
}

fn arg_keys(tool: Option<&McpToolInfo>, args: &Map<String, Json>) -> Vec<String> {
    let mut keys: Vec<String> = schema_props(tool).into_iter().map(|(key, _)| key).collect();
    for key in args.keys() {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    keys
}

pub(super) fn put_arg(args: &mut Map<String, Json>, key: &str, text: &str, ty: Option<&str>, keep_empty: bool) {
    let empty = if ty == Some("string") { text.is_empty() } else { text.trim().is_empty() };
    if empty {
        if keep_empty {
            args.insert(key.to_owned(), Json::String(String::new()));
        } else {
            args.remove(key);
        }
    } else {
        args.insert(key.to_owned(), json_value(text, ty));
    }
}

/// Set a Parallel's lanes or a Wait for all's inputs to `count` as one undoable edit,
/// moving/removing wires on removed lanes so the graph stays valid.
pub(super) fn port_count_edit(flow: &Flow, scope: &[NodeId], id: &NodeId, count: u8) -> Option<Edit> {
    let graph = edit::graph(flow, scope)?;
    let node = graph.node(id)?;
    let mut after = node.kind.clone();
    let (was, outputs) = match &mut after {
        NodeKind::Parallel { lanes } => (std::mem::replace(lanes, count), true),
        NodeKind::WaitForAll { inputs } => (std::mem::replace(inputs, count), false),
        _ => return None,
    };
    if count == was {
        return None;
    }
    let set = Edit::SetNode { scope: scope.to_vec(), node: id.clone(), before: node.kind.clone(), after };
    if count > was {
        return Some(set);
    }
    let gone: Vec<PortId> = (count..was).map(|ix| PortId::new(ports::lane(ix))).collect();
    fn end(wire: &Wire, outputs: bool) -> &dove_flow::model::PortRef {
        if outputs { &wire.from } else { &wire.to }
    }
    let mut kept_taken: Vec<PortId> = graph
        .wires
        .iter()
        .filter(|wire| &end(wire, outputs).node == id && !gone.contains(&end(wire, outputs).port))
        .map(|wire| end(wire, outputs).port.clone())
        .collect();
    let mut edits = vec![set];
    let mut removed = std::collections::BTreeSet::new();
    for wire in &graph.wires {
        if &end(wire, outputs).node != id || !gone.contains(&end(wire, outputs).port) {
            continue;
        }
        let free = (0..count).rev().map(|ix| PortId::new(ports::lane(ix))).find(|port| !kept_taken.contains(port));
        match free {
            Some(port) => {
                kept_taken.push(port.clone());
                let mut moved = wire.clone();
                if outputs {
                    moved.from.port = port;
                } else {
                    moved.to.port = port;
                }
                edits.push(Edit::SetWire { scope: scope.to_vec(), before: wire.clone(), after: moved });
            }
            None => {
                removed.insert(wire.id.clone());
            }
        }
    }
    if let Some(rm) = Edit::remove(flow, scope, &Default::default(), &removed) {
        edits.push(rm);
    }
    Some(if edits.len() == 1 { edits.pop().unwrap() } else { Edit::Batch(edits) })
}

type Write = Rc<dyn Fn(String, &mut App)>;

/// A field's key: what it edits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    owner: String,
    field: String,
}

pub struct Inspector {
    doc: Entity<FlowDoc>,
    lines: HashMap<Key, (Entity<InputState>, Rc<RefCell<Write>>, Subscription)>,
    areas: HashMap<Key, (Entity<TextareaState>, Subscription)>,
    /// The model select's bounds, for the picker.
    model_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Focus the name once it's shown: Rename asked for it with the node
    /// just selected, before its fields were made.
    name_wanted: bool,
    pub(super) mcp: Mcp,
    mcp_task: Option<Task<()>>,
    definitions: Vec<String>,
    _defs_task: Option<Task<()>>,
    tools_sheet: Option<ToolsSheet>,
    report_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorEvent> for Inspector {}

fn agent_mut(kind: &mut NodeKind) -> Option<&mut AgentNode> {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => Some(agent),
        _ => None,
    }
}

const EFFORTS: [(Option<Effort>, &str); 6] = [
    (None, "Default"),
    (Some(Effort::Low), "Low"),
    (Some(Effort::Medium), "Medium"),
    (Some(Effort::High), "High"),
    (Some(Effort::XHigh), "Extra high"),
    (Some(Effort::Max), "Max"),
];

fn effort_label(effort: Option<Effort>) -> &'static str {
    EFFORTS.iter().find(|(choice, _)| *choice == effort).map_or("Default", |(_, label)| *label)
}

const MERGE_MODES: [(Option<MergeMode>, &str); 4] = [
    (None, "Project default"),
    (Some(MergeMode::Patch), "Apply patch"),
    (Some(MergeMode::Markers), "Conflict markers"),
    (Some(MergeMode::Review), "Hold for review"),
];

fn merge_label(mode: Option<MergeMode>) -> &'static str {
    MERGE_MODES.iter().find(|(choice, _)| *choice == mode).map_or("Project default", |(_, label)| *label)
}

fn load_definitions(cwd: Option<std::path::PathBuf>) -> Vec<String> {
    let found = native::agent_dir()
        .zip(cwd.or_else(|| std::env::current_dir().ok()))
        .map(|(agent_dir, cwd)| dove_agent::discover_agents(&cwd, &agent_dir).into_iter().map(|def| def.name).collect::<Vec<_>>());
    match found {
        Some(names) if !names.is_empty() => names,
        _ => dove_flow::default::bundled().into_iter().map(|def| def.name).collect(),
    }
}

/// Reusable Guards chips + "+ Add guard" dropdown (used for both agent-level and flow-level guards).
pub(super) fn guards_control(
    id_prefix: &'static str,
    refs: &[GuardRef],
    on_change: Rc<dyn Fn(Vec<GuardRef>, &mut App)>,
    t: &Tokens,
    cx: &mut App,
) -> Div {
    let library_entity = GuardLibrary::global(cx);
    let root = crate::ai::project_root(cx);
    library_entity.update(cx, |lib, cx| lib.ensure_loaded(root, cx));
    let catalog_guards: Vec<(String, String)> =
        library_entity.read(cx).catalog().guards.iter().map(|g| (g.id.to_string(), g.name.clone())).collect();
    let name_of = |guard_ref: &GuardRef| -> String {
        match guard_ref {
            GuardRef::Id(id) => catalog_guards.iter().find(|(gid, _)| gid == id).map_or_else(|| id.clone(), |(_, name)| name.clone()),
            GuardRef::Inline { name, .. } => format!("{name} · in this flow"),
        }
    };

    let mut chips = h_flex().w_full().gap(px(6.)).flex_wrap();
    if refs.is_empty() {
        chips = chips.child(div().text_size(px(12.)).text_color(t.text_muted).child("No extra guards"));
    } else {
        for (ix, guard_ref) in refs.iter().enumerate() {
            let rest: Vec<GuardRef> = refs.iter().enumerate().filter(|(other, _)| *other != ix).map(|(_, kept)| kept.clone()).collect();
            let on_change = on_change.clone();
            chips = chips.child(
                h_flex()
                    .px(px(7.))
                    .py(px(2.))
                    .gap(px(5.))
                    .rounded(px(5.))
                    .bg(t.flow.tool_chip_bg)
                    .child(Icon::new(IconName::ShieldCheck).size(px(12.)).text_color(t.text_secondary))
                    .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(name_of(guard_ref)))
                    .child(
                        div()
                            .id((SharedString::from(format!("{id_prefix}-rm")), ix))
                            .cursor_pointer()
                            .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted))
                            .on_click(move |_, _, cx| on_change(rest.clone(), cx)),
                    ),
            );
        }
    }

    let existing = refs.to_vec();
    let add = ui::outline(id_prefix, "Guard", Some(IconName::Plus), t).on_click(move |event, window, cx| {
        let library = GuardLibrary::global(cx);
        let items_src: Vec<(String, String)> =
            library.read(cx).catalog().guards.iter().map(|g| (g.id.to_string(), g.name.clone())).collect();
        let mut items: Vec<crate::kit::MenuItem> = items_src
            .into_iter()
            .map(|(gid, gname)| {
                let on = existing.iter().any(|r| matches!(r, GuardRef::Id(id) if id == &gid));
                let mut next = existing.clone();
                if on {
                    next.retain(|r| !matches!(r, GuardRef::Id(id) if id == &gid));
                } else {
                    next.push(GuardRef::Id(gid));
                }
                let on_change = on_change.clone();
                crate::kit::MenuItem::new(gname).checked(on).on_select(move |_, cx| on_change(next.clone(), cx))
            })
            .collect();
        if items.is_empty() {
            items.push(crate::kit::MenuItem::new("No guards loaded yet").disabled(true));
        }
        super::open_menu(items, event.position(), 240., window, cx);
    });
    v_flex().w_full().gap(px(8.)).child(chips).child(h_flex().child(add))
}

/// "Text", "Files", "Yes or no", "List".
pub fn pin_word(ty: PinType) -> &'static str {
    match ty {
        PinType::Text => "Text",
        PinType::Files => "Files",
        PinType::YesNo => "Yes or no",
        PinType::List => "List",
    }
}

/// What a trigger node says it starts from.
fn trigger_note(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::OnPrompt => "When you pick this flow for a task, the task's words are its request.",
        NodeKind::OnPrComment { .. } => "When someone comments on a pull request of this project.",
        NodeKind::OnFileSave { .. } => "When a file matching the pattern is saved.",
        NodeKind::OnSchedule { .. } => "At the time you set, while Dove is open.",
        NodeKind::OnMerge { .. } => "When a branch is merged.",
        NodeKind::OnIssue { .. } => "When an issue is opened.",
        NodeKind::OnPullRequest { .. } => "When a pull request opens.",
        _ => "",
    }
}

impl Inspector {
    pub fn new(doc: Entity<FlowDoc>, cx: &mut Context<Self>) -> Self {
        let guard_library = GuardLibrary::global(cx);
        let guard_root = crate::ai::project_root(cx);
        guard_library.update(cx, |lib, cx| lib.ensure_loaded(guard_root, cx));
        let subscriptions = vec![
            cx.subscribe(&doc, |this: &mut Self, _, event: &DocEvent, cx| {
                if matches!(event, DocEvent::ScopeChanged | DocEvent::SelectionChanged) {
                    // Fields of what's no longer shown go; they're made again on the way back.
                    this.lines.retain(|key, _| key.owner == "flow");
                    this.areas.retain(|key, _| key.owner == "flow");
                    if matches!(this.mcp, Mcp::Failed(_)) {
                        this.mcp = Mcp::Idle;
                    }
                    this.tools_sheet = None;
                    this.report_open = false;
                }
                cx.notify();
            }),
            cx.observe(&guard_library, |_, _, cx| cx.notify()),
        ];
        let cwd = crate::ai::project_root(cx);
        let defs_task = cx.spawn(async move |this, cx| {
            let defs = cx.background_executor().spawn(async move { load_definitions(cwd) }).await;
            let _ = this.update(cx, |this, cx| {
                this.definitions = defs;
                cx.notify();
            });
        });
        Self {
            doc,
            lines: HashMap::new(),
            areas: HashMap::new(),
            model_bounds: Rc::default(),
            name_wanted: false,
            mcp: Mcp::Idle,
            mcp_task: None,
            definitions: Vec::new(),
            _defs_task: Some(defs_task),
            tools_sheet: None,
            report_open: false,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn doc_weak(&self) -> WeakEntity<FlowDoc> {
        self.doc.downgrade()
    }

    pub(super) fn line_field(
        &mut self,
        owner: &str,
        field: impl Into<String>,
        value: &str,
        placeholder: &'static str,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        self.line(owner, field, value, placeholder, write, window, cx)
    }

    pub(super) fn open_tools_sheet(&mut self, node: NodeId, expand: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_mcp(cx);
        self.report_open = false;
        self.tools_sheet = Some(ToolsSheet::new(node, expand, window, cx));
        cx.notify();
    }

    pub(super) fn open_report_sheet(&mut self, cx: &mut Context<Self>) {
        self.ensure_mcp(cx);
        self.tools_sheet = None;
        self.report_open = true;
        cx.notify();
    }

    pub(super) fn toggle_tools_server_expanded(&mut self, server: &str, cx: &mut Context<Self>) {
        if let Some(sheet) = &mut self.tools_sheet {
            if !sheet.expanded.remove(server) {
                sheet.expanded.insert(server.to_owned());
            }
            cx.notify();
        }
    }

    pub(super) fn close_sheets(&mut self, cx: &mut Context<Self>) -> bool {
        if self.tools_sheet.take().is_some() || std::mem::take(&mut self.report_open) {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub(super) fn clear_owner_lines(&mut self, owner: &str) {
        self.lines.retain(|key, _| key.owner != owner);
    }

    /// Load the project's MCP servers and their tools in the background,
    /// reloading if `AgentStore` now knows a server absent from the cached snapshot.
    pub(super) fn ensure_mcp(&mut self, cx: &mut Context<Self>) {
        match &self.mcp {
            Mcp::Loading => return,
            Mcp::Failed(_) => return,
            Mcp::Ready(servers) => {
                let missing = crate::agents::AgentStore::read_global(cx)
                    .mcp_servers()
                    .iter()
                    .any(|known| !servers.iter().any(|server| server.server == known.name.as_ref()));
                if !missing {
                    return;
                }
            }
            Mcp::Idle => {}
        }
        self.mcp = Mcp::Loading;
        let cwd = crate::ai::project_root(cx).or_else(|| std::env::current_dir().ok());
        self.mcp_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(cwd) = cwd else { return Ok(Vec::new()) };
                    native::mcp_tools(&cwd).map_err(|err| SharedString::from(format!("MCP servers couldn't be read: {err:#}")))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.mcp = match result {
                    Ok(servers) => Mcp::Ready(servers),
                    Err(err) => Mcp::Failed(err),
                };
                this.mcp_task = None;
                cx.notify();
            });
        }));
    }

    /// A one-line field for `key`, holding `value` unless it has the keys.
    fn line(
        &mut self,
        owner: &str,
        field: impl Into<String>,
        value: &str,
        placeholder: &'static str,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let key = Key { owner: owner.to_owned(), field: field.into() };
        if let Some((state, writer, _)) = self.lines.get(&key) {
            *writer.borrow_mut() = write;
            let state = state.clone();
            let focused = Focusable::focus_handle(state.read(cx), cx).is_focused(window);
            if !focused && state.read(cx).value().as_ref() != value {
                state.update(cx, |state, cx| state.set_value(value.to_owned(), window, cx));
            }
            return state;
        }
        let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value.to_owned()));
        let writer = Rc::new(RefCell::new(write));
        let writer_cb = writer.clone();
        let subscription = cx.subscribe(&state, move |_, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                let write = writer_cb.borrow().clone();
                write(text, cx);
            }
        });
        self.lines.insert(key, (state.clone(), writer, subscription));
        state
    }

    /// A text area for `key` (instructions, a question).
    fn area(
        &mut self,
        owner: &str,
        field: impl Into<String>,
        value: &str,
        placeholder: &'static str,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        let key = Key { owner: owner.to_owned(), field: field.into() };
        if let Some((state, _)) = self.areas.get(&key) {
            let state = state.clone();
            let focused = Focusable::focus_handle(state.read(cx), cx).is_focused(window);
            if !focused && state.read(cx).value().as_ref() != value {
                state.update(cx, |state, cx| state.set_value(value.to_owned(), window, cx));
            }
            return state;
        }
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).placeholder(placeholder).default_value(value.to_owned()));
        let subscription = cx.subscribe(&state, move |_, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                write(text, cx);
            }
        });
        self.areas.insert(key, (state.clone(), subscription));
        state
    }

    /// Focus the selected node's name (the node menu's Rename, F2, a name
    /// problem's Fix › Rename), now or when it's next drawn.
    pub fn focus_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.lines.iter().find(|(key, _)| key.field == "name" && key.owner != "flow").map(|(_, field)| field) {
            Some((state, _, _)) => state.update(cx, |state, cx| state.focus(window, cx)),
            None if self.doc.read(cx).selection().single_node().is_some() => {
                self.name_wanted = true;
                cx.notify();
            }
            None => {}
        }
    }

    /// Writes a kind field of `node` (`typing` groups keystrokes).
    fn kind_writer(&self, node: &NodeId, field: &'static str, put: impl Fn(&mut NodeKind, String) + 'static) -> Write {
        let doc = self.doc.downgrade();
        let node = node.clone();
        Rc::new(move |text, cx| {
            let _ = doc.update(cx, |doc, cx| doc.update_node(&node, Some(field), |kind| put(kind, text), cx));
        })
    }

    fn render_head(
        &mut self,
        owner: &str,
        icon: IconName,
        color: NodeColor,
        name: &str,
        set_color: Rc<dyn Fn(NodeColor, &mut App)>,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let state = self.line(owner, "name", name, "Name", write, window, cx);
        if std::mem::take(&mut self.name_wanted) {
            state.update(cx, |state, cx| state.focus(window, cx));
        }
        let shown = hue(color, &t);
        h_flex()
            .w_full()
            .flex_none()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex_none()
                    .size(px(30.))
                    .rounded(px(8.))
                    .bg(with_alpha(shown, 0x2e))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(if icon == IconName::Bot { 19. } else { 14. })).text_color(shown)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        ui::field_box(&t)
                            .w(px(230.))
                            .h(px(28.))
                            .child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))),
                    )
                    .child(h_flex().gap(px(6.)).children(COLORS.iter().enumerate().map(|(ix, choice)| {
                        let set_color = set_color.clone();
                        let choice = *choice;
                        div()
                            .id(("flow-node-color", ix))
                            .size(px(13.))
                            .rounded(px(7.))
                            .bg(hue(choice, &t))
                            .cursor_pointer()
                            .when(choice == color, |dot| dot.border_2().border_color(t.toggle_knob))
                            .on_click(move |_, _, cx| set_color(choice, cx))
                    }))),
            )
    }

    // A node.

    fn render_node(&mut self, node: Node, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let owner = format!("node:{}", node.id);
        let flow = self.doc.read(cx).flow().clone();
        if let NodeKind::Swarm { swarm } = &node.kind {
            return self.render_team(swarm.clone(), Some(node.clone()), window, cx);
        }
        let name = geometry::node_title(&flow.swarms, &node);
        let write_name: Write = {
            let doc = doc.clone();
            let id = id.clone();
            Rc::new(move |text, cx| {
                let _ = doc.update(cx, |doc, cx| doc.update_whole(&id, Some("name"), |node| edit::set_name(node, text), cx));
            })
        };
        let set_color: Rc<dyn Fn(NodeColor, &mut App)> = {
            let doc = doc.clone();
            let id = id.clone();
            Rc::new(move |color, cx| {
                let _ = doc.update(cx, |doc, cx| doc.update_whole(&id, None, |node| node.color = Some(color), cx));
            })
        };
        let head =
            self.render_head(&owner, node_card::node_icon(&node), geometry::node_color(&node), &name, set_color, write_name, window, cx);
        let mut body = v_flex().w_full().child(head);
        let node_problems: Vec<dove_flow::Problem> = self.doc.read(cx).node_problems(&id).into_iter().cloned().collect();
        if !node_problems.is_empty() {
            let can_safe = self.doc.read(cx).can_make_safe();
            body = body.child(problems_section("Problems", &node_problems, false, can_safe.then(|| self.make_safe_cb(cx)), &t));
        }
        match &node.kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                body = body.children(self.render_agent(&node, agent, &owner, window, cx));
            }
            NodeKind::Branch { condition } => body = body.children(self.render_check(&node, condition, &owner, window, cx)),
            NodeKind::Parallel { lanes } => {
                let lanes = *lanes;
                let doc = doc.clone();
                let id = id.clone();
                body = body.child(
                    ui::section("Parallel lanes", None, &t)
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .child(div().text_size(px(12.5)).text_color(t.text).child("Lanes"))
                                .child(div().flex_1())
                                .child(ui::stepper("flow-parallel-lanes", lanes.to_string(), "at once", &t, move |up, _, cx| {
                                    let next = if up { lanes.saturating_add(1).min(8) } else { lanes.saturating_sub(1).max(2) };
                                    let _ = doc.update(cx, |doc, cx| {
                                        if let Some(edit) = port_count_edit(doc.flow(), doc.scope(), &id, next) {
                                            doc.apply(edit, cx);
                                        }
                                    });
                                })),
                        )
                        .child(note("Hands the work to every lane at once.", &t)),
                );
            }
            NodeKind::WaitForAll { inputs } => {
                let inputs = *inputs;
                let doc = doc.clone();
                let id = id.clone();
                body = body.child(
                    ui::section("Wait for all", None, &t)
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.))
                                .child(div().text_size(px(12.5)).text_color(t.text).child("Inputs"))
                                .child(div().flex_1())
                                .child(ui::stepper("flow-wait-inputs", inputs.to_string(), "results", &t, move |up, _, cx| {
                                    let next = if up { inputs.saturating_add(1).min(8) } else { inputs.saturating_sub(1).max(2) };
                                    let _ = doc.update(cx, |doc, cx| {
                                        if let Some(edit) = port_count_edit(doc.flow(), doc.scope(), &id, next) {
                                            doc.apply(edit, cx);
                                        }
                                    });
                                })),
                        )
                        .child(note("Goes on once every input has a result.", &t)),
                );
            }
            NodeKind::LoopUntil { condition, max_rounds } => {
                body = body.children(self.render_loop_until(&node, condition, *max_rounds, &owner, window, cx));
            }
            NodeKind::Commit { message, push } => {
                body = body.children(self.render_commit(&node, message, *push, &owner, window, cx));
            }
            NodeKind::McpTool { server, tool, args, .. } => {
                body = body.children(self.render_mcp_tool(&node, server, tool, args, &owner, window, cx));
            }
            NodeKind::AskMeFirst { question, answers, choices, wait_mins, if_no_answer, notify, .. } => {
                body = body.children(self.render_ask_me(
                    &node,
                    question,
                    *answers,
                    choices,
                    *wait_mins,
                    *if_no_answer,
                    *notify,
                    &owner,
                    window,
                    cx,
                ));
            }
            NodeKind::RunCommand { command, timeout_secs, .. } => {
                let write = self.kind_writer(&id, "command", |kind, text| {
                    if let NodeKind::RunCommand { command, .. } = kind {
                        *command = text;
                    }
                });
                let state = self.line(&owner, "command", command, "cargo test -p dove", write, window, cx);
                let write_timeout = self.kind_writer(&id, "timeout", |kind, text| {
                    if let NodeKind::RunCommand { timeout_secs, .. } = kind {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            *timeout_secs = None;
                        } else if let Ok(secs) = trimmed.parse::<u32>() {
                            *timeout_secs = Some(secs.max(1));
                        }
                    }
                });
                let timeout_text = timeout_secs.map(|s| s.to_string()).unwrap_or_default();
                let timeout_state = self.line(&owner, "timeout", &timeout_text, "no timeout", write_timeout, window, cx);
                body = body
                    .child(ui::section("Command", None, &t).child(mono_box(&state, &t)))
                    .child(ui::section("Timeout (seconds)", None, &t).child(mono_box(&timeout_state, &t)));
            }
            NodeKind::RunTests { filter, command, .. } => {
                let write = self.kind_writer(&id, "filter", |kind, text| {
                    if let NodeKind::RunTests { filter, .. } = kind {
                        *filter = (!text.trim().is_empty()).then_some(text);
                    }
                });
                let state = self.line(&owner, "filter", filter.as_deref().unwrap_or(""), "every test", write, window, cx);
                body = body.child(
                    ui::section("Which tests", None, &t)
                        .child(mono_box(&state, &t))
                        .child(note("passed is yes when every test passed.", &t)),
                );
                let write = self.kind_writer(&id, "test-command", |kind, text| {
                    if let NodeKind::RunTests { command, .. } = kind {
                        *command = (!text.trim().is_empty()).then_some(text);
                    }
                });
                let state = self.line(
                    &owner,
                    "test-command",
                    command.as_deref().unwrap_or(""),
                    "detected (cargo test, pytest, npm test…)",
                    write,
                    window,
                    cx,
                );
                body = body.child(
                    ui::section("Command", None, &t)
                        .child(mono_box(&state, &t))
                        .child(note("Runs instead of the detected test command, in the project folder.", &t)),
                );
            }
            NodeKind::Build { check_only, .. } => {
                let on = *check_only;
                let doc = doc.clone();
                let id = id.clone();
                body = body.child(ui::section("Build", None, &t).child(switch_row(
                    "flow-build-check",
                    "Only check, don't build",
                    on,
                    &t,
                    move |on, _, cx| {
                        let _ = doc.update(cx, |doc, cx| {
                            doc.update_node(
                                &id,
                                None,
                                |kind| {
                                    if let NodeKind::Build { check_only, .. } = kind {
                                        *check_only = on;
                                    }
                                },
                                cx,
                            )
                        });
                    },
                )));
            }
            NodeKind::OpenPullRequest { title, draft } => {
                let write = self.kind_writer(&id, "title", |kind, text| {
                    if let NodeKind::OpenPullRequest { title, .. } = kind {
                        *title = text;
                    }
                });
                let state = self.line(&owner, "pr-title", title, "Written from the changes", write, window, cx);
                let on = *draft;
                let doc = doc.clone();
                let id = id.clone();
                body = body.child(
                    ui::section("Pull request", None, &t)
                        .child(ui::field_box(&t).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))))
                        .child(switch_row("flow-pr-draft", "Open it as a draft", on, &t, move |on, _, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::OpenPullRequest { draft, .. } = kind {
                                            *draft = on;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })),
                );
            }
            NodeKind::ReportToYou(report) => {
                body = body.children(self.render_report(&node, report, cx));
            }
            kind if kind.is_trigger() => body = body.child(self.render_trigger(&node, &owner, window, cx)),
            NodeKind::SwarmInput => {
                body = body
                    .child(ui::section("From the flow", None, &t).child(note("What the team node gets: its request goes to the Lead.", &t)))
            }
            NodeKind::SwarmOutput { outputs } => {
                let joined = outputs.join(", ");
                let write = self.kind_writer(&id, "swarm-outputs", |kind, text| {
                    if let NodeKind::SwarmOutput { outputs } = kind {
                        *outputs = text.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
                    }
                });
                let state = self.line(&owner, "swarm-outputs", &joined, "findings, notes", write, window, cx);
                body = body.child(
                    ui::section("Outputs", None, &t)
                        .child(mono_box(&state, &t))
                        .child(note("Comma-separated names: each becomes a result port on the Team node outside.", &t)),
                );
            }
            _ => {}
        }
        body
    }

    fn render_agent(&mut self, node: &Node, agent: &AgentNode, owner: &str, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let flow = self.doc.read(cx).flow().clone();
        let graph = self.doc.read(cx).graph().clone();
        let mut out = Vec::new();

        // Model & Effort.
        let (model, logo) = models::label(&agent.model);
        let bounds = self.model_bounds.clone();
        let current_effort = geometry::agent_effort(agent);
        let model_select = {
            let anchor = bounds.clone();
            let id = id.clone();
            ui::select("flow-model", model, Some(node_card::model_glyph(logo, 13., t.text)), &t)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(InspectorEvent::PickModel { node: id.clone(), anchor: anchor.get() })
                }))
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
                .relative()
        };
        let effort = {
            let doc = doc.clone();
            let id = id.clone();
            ui::select("flow-effort", effort_label(current_effort), None, &t).on_click(move |event, window, cx| {
                let items = EFFORTS
                    .iter()
                    .map(|&(choice, label)| {
                        let doc = doc.clone();
                        let id = id.clone();
                        crate::kit::MenuItem::new(label).checked(choice == current_effort).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.model = geometry::strip_effort(&agent.model).to_owned();
                                            agent.effort = choice;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                super::open_menu(items, event.position(), 160., window, cx);
            })
        };
        out.push(
            ui::section("Model", None, &t).child(h_flex().w_full().gap(px(8.)).child(model_select).child(div().flex_1()).child(effort)),
        );

        // Purpose (what a lead reads to decide when to hand this agent work, and shown on team cards).
        let write_purpose = self.kind_writer(&id, "purpose", |kind, text| {
            if let Some(agent) = agent_mut(kind) {
                agent.purpose = text;
            }
        });
        let purpose_state =
            self.area(owner, "purpose", &agent.purpose, "When a lead should hand this agent work", write_purpose, window, cx);
        out.push(ui::section("Purpose", None, &t).child(area_box(&purpose_state, &t)));

        // Instructions.
        let write = self.kind_writer(&id, "instructions", |kind, text| {
            if let Some(agent) = agent_mut(kind) {
                agent.instructions = text;
            }
        });
        let state = self.area(owner, "instructions", &agent.instructions, "What this agent does", write, window, cx);
        out.push(ui::section("Instructions", None, &t).child(area_box(&state, &t)));

        // What it gets.
        let mut gets = ui::section("What it gets", None, &t);
        for wire in graph.wires.iter().filter(|wire| wire.to.node == id && wire.kind == WireKind::Results) {
            let from = graph.node(&wire.from.node);
            let source = from.map(|from| geometry::node_title(&flow.swarms, from)).unwrap_or_default();
            let pin = geometry::source_pin(from, &flow.swarms, &wire.from.port);
            let label = from
                .and_then(|from| dove_flow::ports::find(&from.kind, &flow.swarms, &wire.from.port))
                .map(|port| port.label.clone())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| wire.from.port.to_string());
            let doc = doc.clone();
            let wire_id = wire.id.clone();
            gets = gets.child(
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .child(ui::dot(node_card::pin_color(pin, &t.flow)))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("from {source}")))
                    .child(
                        div()
                            .id(SharedString::from(format!("flow-input-x-{wire_id}")))
                            .cursor_pointer()
                            .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted))
                            .on_click(move |_, _, cx| {
                                let _ = doc.update(cx, |doc, cx| {
                                    if let Some(edit) = Edit::remove(
                                        doc.flow(),
                                        doc.scope(),
                                        &Default::default(),
                                        &std::collections::BTreeSet::from([wire_id.clone()]),
                                    ) {
                                        doc.apply(edit, cx);
                                    }
                                });
                            }),
                    ),
            );
        }
        {
            let id = id.clone();
            gets = gets.child(ui::add_link("flow-add-input", "Add an input", &t).on_click(cx.listener(
                move |_, event: &ClickEvent, _, cx| cx.emit(InspectorEvent::AddInput { node: id.clone(), at: event.position() }),
            )));
        }
        let conversation = agent.sees_conversation;
        let files = !agent.no_project_files;
        {
            let doc = doc.clone();
            let id = id.clone();
            gets = gets.child(switch_row("flow-conversation", "The task's conversation", conversation, &t, move |on, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let Some(agent) = agent_mut(kind) {
                                agent.sees_conversation = on;
                            }
                        },
                        cx,
                    )
                });
            }));
        }
        {
            let doc = doc.clone();
            let id = id.clone();
            gets = gets.child(switch_row("flow-project-files", "Project files, read only", files, &t, move |on, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let Some(agent) = agent_mut(kind) {
                                agent.no_project_files = !on;
                            }
                        },
                        cx,
                    )
                });
            }));
        }
        gets = gets.child(
            h_flex()
                .w_full()
                .px(px(8.))
                .py(px(6.))
                .gap(px(6.))
                .rounded(px(6.))
                .bg(with_alpha(t.yellow, 0x14))
                .child(Icon::new(IconName::Eye).size(px(15.)).text_color(t.yellow))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(t.text_secondary)
                        .child("Only what's plugged in or switched on is sent."),
                ),
        );
        out.push(gets);

        // Can ask.
        let mut asks = ui::section("Can ask", None, &t);
        let mut any_ask = false;
        for wire in graph.wires.iter().filter(|wire| geometry::is_ask(wire) && wire.from.node == id) {
            any_ask = true;
            let Some(asked) = graph.node(&wire.to.node) else { continue };
            let ask = wire.ask.clone().unwrap_or_default();
            let doc_rm = doc.clone();
            let wire_edit = wire.id.clone();
            let wire_rm = wire.id.clone();
            let hover = t.hover_bg;
            asks = asks.child(
                h_flex()
                    .id(SharedString::from(format!("flow-ask-row-{wire_edit}")))
                    .w_full()
                    .h(px(24.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                        cx.emit(InspectorEvent::EditWire { wire: wire_edit.clone(), at: event.position() });
                    }))
                    .child(ui::dot(hue(geometry::node_color(asked), &t)))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, asked)))
                    .when(!ask.purpose.trim().is_empty(), |row| {
                        row.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(ask.purpose.clone()))
                    })
                    .child(div().flex_1())
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("up to {}×", ask.max)))
                    .child(
                        div()
                            .id(SharedString::from(format!("flow-ask-x-{wire_rm}")))
                            .cursor_pointer()
                            .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                let _ = doc_rm.update(cx, |doc, cx| {
                                    if let Some(edit) = Edit::remove(
                                        doc.flow(),
                                        doc.scope(),
                                        &Default::default(),
                                        &std::collections::BTreeSet::from([wire_rm.clone()]),
                                    ) {
                                        doc.apply(edit, cx);
                                    }
                                });
                            }),
                    ),
            );
        }
        if !any_ask {
            asks = asks.child(div().text_size(px(12.)).text_color(t.text_muted).child("Drag from can ask onto another agent, or add one."));
        }
        {
            let id = id.clone();
            asks = asks.child(ui::add_link("flow-add-ask", "Add an agent it can ask", &t).on_click(
                cx.listener(move |_, event: &ClickEvent, _, cx| cx.emit(InspectorEvent::AddAsk { node: id.clone(), at: event.position() })),
            ));
        }
        out.push(asks);

        // Can talk.
        let mut talks = ui::section("Can talk", None, &t);
        let mut any_talk = false;
        for wire in graph.wires.iter().filter(|wire| geometry::is_talk(wire) && (wire.from.node == id || wire.to.node == id)) {
            any_talk = true;
            let self_loop = wire.from.node == wire.to.node;
            let peer_id = if wire.from.node == id { &wire.to.node } else { &wire.from.node };
            let Some(peer) = graph.node(peer_id) else { continue };
            let label = if self_loop { "Own copies".to_owned() } else { geometry::node_title(&flow.swarms, peer) };
            let doc_rm = doc.clone();
            let wire_edit = wire.id.clone();
            let wire_rm = wire.id.clone();
            let hover = t.hover_bg;
            talks = talks.child(
                h_flex()
                    .id(SharedString::from(format!("flow-talk-row-{wire_edit}")))
                    .w_full()
                    .h(px(24.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                        cx.emit(InspectorEvent::EditWire { wire: wire_edit.clone(), at: event.position() });
                    }))
                    .child(ui::dot(t.flow.talk))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(label))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id(SharedString::from(format!("flow-talk-x-{wire_rm}")))
                            .cursor_pointer()
                            .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                let _ = doc_rm.update(cx, |doc, cx| {
                                    if let Some(edit) = Edit::remove(
                                        doc.flow(),
                                        doc.scope(),
                                        &Default::default(),
                                        &std::collections::BTreeSet::from([wire_rm.clone()]),
                                    ) {
                                        doc.apply(edit, cx);
                                    }
                                });
                            }),
                    ),
            );
        }
        if !any_talk {
            talks = talks
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("Drag between can talk diamonds on cards, or add a peer."));
        }
        {
            let id = id.clone();
            talks = talks.child(ui::add_link("flow-add-talk", "Add a peer it can talk to", &t).on_click(cx.listener(
                move |_, event: &ClickEvent, _, cx| cx.emit(InspectorEvent::AddTalk { node: id.clone(), at: event.position() }),
            )));
        }
        out.push(talks);

        // Can use.
        let chips = grant_chips(&agent.tools);
        let mut uses = h_flex().w_full().gap(px(6.)).flex_wrap();
        if chips.is_empty() {
            uses = uses.child(div().text_size(px(12.5)).text_color(t.text_muted).child("No tools"));
        } else {
            let hover = t.surface_hover;
            let chip_hover = t.hover_bg;
            for chip in chips {
                let label = chip.label();
                let key = chip.id_suffix();
                let expand = match &chip {
                    ToolGrantChip::McpServer { name, .. } => Some(name.clone()),
                    _ => None,
                };
                let doc = doc.clone();
                let id_rm = id.clone();
                let id_chip = id.clone();
                uses = uses.child(
                    h_flex()
                        .items_center()
                        .gap(px(3.))
                        .pl(px(6.))
                        .pr(px(4.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .bg(t.flow.tool_chip_bg)
                        .child(
                            div()
                                .id(SharedString::from(format!("flow-tool-chip-{key}")))
                                .text_size(px(11.5))
                                .text_color(t.text_secondary)
                                .cursor_pointer()
                                .rounded(px(3.))
                                .hover(move |style| style.bg(chip_hover))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_tools_sheet(id_chip.clone(), expand.clone(), window, cx);
                                }))
                                .child(label.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("flow-tool-x-{key}")))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(14.))
                                .rounded(px(3.))
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .control(accesskit::Role::Button, format!("Remove {label}"), &t)
                                .child(Icon::new(IconName::X).size(px(11.)).text_color(t.text_muted))
                                .on_click(move |_, _, cx| {
                                    let _ = doc.update(cx, |doc, cx| {
                                        doc.update_node(
                                            &id_rm,
                                            None,
                                            |kind| {
                                                if let Some(agent) = agent_mut(kind) {
                                                    remove_tool_grant(&mut agent.tools, &chip);
                                                }
                                            },
                                            cx,
                                        )
                                    });
                                }),
                        ),
                );
            }
        }
        let tool_actions = {
            let id_quick = id.clone();
            let id_sheet = id.clone();
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(ui::outline("flow-add-tool", "Tool", Some(IconName::Plus), &t).on_click(cx.listener(
                    move |_, event: &ClickEvent, _, cx| cx.emit(InspectorEvent::Tools { node: id_quick.clone(), at: event.position() }),
                )))
                .child(ui::outline("flow-choose-tools", "Choose tools…", None, &t).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| this.open_tools_sheet(id_sheet.clone(), None, window, cx)),
                ))
        };
        out.push(ui::section("Can use", None, &t).child(uses).child(tool_actions));

        // Based on (agent definition).
        let def_label = agent.definition.clone().unwrap_or_else(|| "None".to_owned());
        let def_select = {
            let doc = doc.clone();
            let id = id.clone();
            let current = agent.definition.clone();
            let mut defs = self.definitions.clone();
            if let Some(cur) = &current
                && !defs.contains(cur)
            {
                defs.push(cur.clone());
            }
            ui::select("flow-based-on", def_label, None, &t).on_click(move |event, window, cx| {
                let mut items = Vec::with_capacity(defs.len() + 1);
                {
                    let doc = doc.clone();
                    let id = id.clone();
                    items.push(crate::kit::MenuItem::new("None").checked(current.is_none()).on_select(move |_, cx| {
                        let _ = doc.update(cx, |doc, cx| {
                            doc.update_node(
                                &id,
                                None,
                                |kind| {
                                    if let Some(agent) = agent_mut(kind) {
                                        agent.definition = None;
                                    }
                                },
                                cx,
                            )
                        });
                    }));
                }
                for name in &defs {
                    let doc = doc.clone();
                    let id = id.clone();
                    let picked = name.clone();
                    items.push(crate::kit::MenuItem::new(name.clone()).checked(current.as_deref() == Some(name.as_str())).on_select(
                        move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.definition = Some(picked.clone());
                                        }
                                    },
                                    cx,
                                )
                            });
                        },
                    ));
                }
                super::open_menu(items, event.position(), 220., window, cx);
            })
        };
        out.push(ui::section("Based on", None, &t).child(def_select));

        // Per-agent Guards.
        {
            let doc_g = doc.clone();
            let id_g = id.clone();
            let on_change: Rc<dyn Fn(Vec<GuardRef>, &mut App)> = Rc::new(move |refs, cx| {
                let _ = doc_g.update(cx, |doc, cx| {
                    doc.update_node(
                        &id_g,
                        None,
                        |kind| {
                            if let Some(agent) = agent_mut(kind) {
                                agent.guards = refs;
                            }
                        },
                        cx,
                    )
                });
            });
            out.push(ui::section("Guards", None, &t).child(guards_control("flow-agent-guard", &agent.guards, on_change, &t, cx)));
        }

        // Limits: copies, per-task budget, isolation worktree & merge mode.
        let copies = agent.limits.copies.max(1);
        let budget = agent.limits.budget_per_task;
        let own_worktree = agent.limits.own_worktree;
        let merge = agent.limits.merge;
        let mut limits_sec = ui::section("Limits", None, &t)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Copies"))
                    .child(div().flex_1())
                    .child({
                        let doc = doc.clone();
                        let id = id.clone();
                        ui::stepper("flow-agent-copies", copies.to_string(), "at once", &t, move |up, _, cx| {
                            let next = if up { copies.saturating_add(1).min(64) } else { copies.saturating_sub(1).max(1) };
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.limits.copies = next;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Budget per task"))
                    .child(div().flex_1())
                    .child({
                        let doc = doc.clone();
                        let id = id.clone();
                        ui::stepper("flow-agent-budget", budget.map_or("any".to_owned(), ui::money), "at most", &t, move |up, _, cx| {
                            let next = step_money(budget, up);
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.limits.budget_per_task = next;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    }),
            )
            .child({
                let doc = doc.clone();
                let id = id.clone();
                switch_row("flow-agent-worktree", "Run in its own worktree", own_worktree, &t, move |on, _, cx| {
                    let _ = doc.update(cx, |doc, cx| {
                        doc.update_node(
                            &id,
                            None,
                            |kind| {
                                if let Some(agent) = agent_mut(kind) {
                                    agent.limits.own_worktree = on;
                                }
                            },
                            cx,
                        )
                    });
                })
            });
        if own_worktree {
            let doc = doc.clone();
            let id = id.clone();
            let merge_select = ui::select("flow-agent-merge", merge_label(merge), None, &t).on_click(move |event, window, cx| {
                let items = MERGE_MODES
                    .iter()
                    .map(|&(choice, label)| {
                        let doc = doc.clone();
                        let id = id.clone();
                        crate::kit::MenuItem::new(label).checked(choice == merge).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.limits.merge = choice;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                super::open_menu(items, event.position(), 190., window, cx);
            });
            limits_sec = limits_sec.child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Merge changes"))
                    .child(div().flex_1())
                    .child(merge_select),
            );
        }
        out.push(limits_sec);

        // Returns.
        let returns = agent.returns.clone().unwrap_or_default();
        let write = self.kind_writer(&id, "returns", |kind, text| {
            if let Some(agent) = agent_mut(kind) {
                agent.returns.get_or_insert_with(Returns::default).name = text;
            }
        });
        let state = self.line(owner, "returns", &returns.name, "answer", write, window, cx);
        let ty_select = {
            let doc = doc.clone();
            let id = id.clone();
            ui::select("flow-returns-type", pin_word(returns.ty), None, &t).on_click(move |event, window, cx| {
                let doc = doc.clone();
                let id = id.clone();
                let items = [PinType::Text, PinType::Files, PinType::YesNo, PinType::List]
                    .into_iter()
                    .map(|ty| {
                        let doc = doc.clone();
                        let id = id.clone();
                        crate::kit::MenuItem::new(pin_word(ty)).checked(ty == returns.ty).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let Some(agent) = agent_mut(kind) {
                                            agent.returns.get_or_insert_with(Returns::default).ty = ty;
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                super::open_menu(items, event.position(), 160., window, cx);
            })
        };
        out.push(ui::section("Returns", None, &t).child(
            h_flex().w_full().gap(px(8.)).child(ty_select).child(div().text_size(px(12.)).text_color(t.text_muted).child("as")).child(
                ui::field_box(&t).w(px(120.)).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))),
            ),
        ));
        out
    }

    fn render_loop_until(
        &mut self,
        node: &Node,
        condition: &Condition,
        max_rounds: u8,
        owner: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let mut out = Vec::new();
        let selected = condition_index(condition);
        let cond_select = {
            let doc = doc.clone();
            let id = id.clone();
            ui::select("flow-loop-cond", CONDITIONS[selected], None, &t).on_click(move |event, window, cx| {
                let items = CONDITIONS
                    .iter()
                    .enumerate()
                    .map(|(ix, label)| {
                        let doc = doc.clone();
                        let id = id.clone();
                        crate::kit::MenuItem::new(*label).checked(ix == selected).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::LoopUntil { condition, .. } = kind
                                            && condition_index(condition) != ix
                                        {
                                            *condition = new_condition(ix);
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                super::open_menu(items, event.position(), 180., window, cx);
            })
        };
        let mut section = ui::section("Stop when", None, &t).child(cond_select);
        match condition {
            Condition::Passed => {
                section = section.child(note("Stops when the round passed.", &t));
            }
            Condition::Contains { text } => {
                let write = self.kind_writer(&id, "loop-contains", |kind, value| {
                    if let NodeKind::LoopUntil { condition: Condition::Contains { text }, .. } = kind {
                        *text = value;
                    }
                });
                let state = self.line(owner, "loop-contains", text, "the words to look for", write, window, cx);
                section = section
                    .child(ui::field_box(&t).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))));
            }
            Condition::Field { path, equals } => {
                let write_path = self.kind_writer(&id, "loop-field-path", |kind, value| {
                    if let NodeKind::LoopUntil { condition: Condition::Field { path, .. }, .. } = kind {
                        *path = value;
                    }
                });
                let path_state = self.line(owner, "loop-field-path", path, "passed", write_path, window, cx);
                let write_eq = self.kind_writer(&id, "loop-field-equals", |kind, value| {
                    if let NodeKind::LoopUntil { condition: Condition::Field { equals, .. }, .. } = kind {
                        *equals = json_value(&value, None);
                    }
                });
                let eq_state = self.line(owner, "loop-field-equals", &condition_field_text(equals), "true", write_eq, window, cx);
                section = section
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Field path"))
                    .child(mono_box(&path_state, &t))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Equals"))
                    .child(mono_box(&eq_state, &t));
            }
            Condition::Judge { question, model } => {
                let shown = if model.trim().is_empty() { "@runner".to_owned() } else { model.clone() };
                let (name, logo) = models::label(&shown);
                let bounds = self.model_bounds.clone();
                let select = {
                    let anchor = bounds.clone();
                    let id = id.clone();
                    ui::select("flow-loop-model", name, Some(node_card::model_glyph(logo, 13., t.text)), &t)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(InspectorEvent::PickModel { node: id.clone(), anchor: anchor.get() })
                        }))
                        .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
                        .relative()
                };
                let write = self.kind_writer(&id, "loop-question", |kind, text| {
                    if let NodeKind::LoopUntil { condition: Condition::Judge { question, .. }, .. } = kind {
                        *question = text;
                    }
                });
                let state = self.area(owner, "loop-question", question, "Good enough to stop?", write, window, cx);
                section = section.child(select).child(area_box(&state, &t));
            }
        }
        out.push(section);
        out.push(
            ui::section("Limit", None, &t).child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child("Max rounds"))
                    .child(div().flex_1())
                    .child(ui::stepper("flow-loop-rounds", max_rounds.to_string(), "rounds", &t, move |up, _, cx| {
                        let next = if up { max_rounds.saturating_add(1).min(20) } else { max_rounds.saturating_sub(1).max(1) };
                        let _ = doc.update(cx, |doc, cx| {
                            doc.update_node(
                                &id,
                                None,
                                |kind| {
                                    if let NodeKind::LoopUntil { max_rounds, .. } = kind {
                                        *max_rounds = next;
                                    }
                                },
                                cx,
                            )
                        });
                    })),
            ),
        );
        out
    }

    fn render_commit(
        &mut self,
        node: &Node,
        message: &CommitMessage,
        push: bool,
        owner: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let is_template = matches!(message, CommitMessage::Template { .. });
        let mut msg = ui::section("Message", None, &t).child({
            let doc = doc.clone();
            let id = id.clone();
            ui::options("flow-commit-msg", &["Written from changes", "Template"], usize::from(is_template), &t, move |ix, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let NodeKind::Commit { message, .. } = kind {
                                match (ix, &*message) {
                                    (0, _) => *message = CommitMessage::Written,
                                    (_, CommitMessage::Written) => *message = CommitMessage::Template { text: String::new() },
                                    _ => {}
                                }
                            }
                        },
                        cx,
                    )
                });
            })
        });
        if let CommitMessage::Template { text } = message {
            let write = self.kind_writer(&id, "commit-template", |kind, value| {
                if let NodeKind::Commit { message: CommitMessage::Template { text }, .. } = kind {
                    *text = value;
                }
            });
            let state = self.area(owner, "commit-template", text, "{summary}", write, window, cx);
            msg = msg.child(area_box(&state, &t));
        }
        let push_section =
            ui::section("Remote", None, &t).child(switch_row("flow-commit-push", "Push after committing", push, &t, move |on, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let NodeKind::Commit { push, .. } = kind {
                                *push = on;
                            }
                        },
                        cx,
                    )
                });
            }));
        vec![msg, push_section]
    }

    fn render_mcp_tool(
        &mut self,
        node: &Node,
        server: &str,
        tool: &str,
        args: &Map<String, Json>,
        owner: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let this = cx.entity().downgrade();

        let mut server_names: Vec<String> = self.mcp.servers().iter().map(|known| known.server.clone()).collect();
        for known in crate::agents::AgentStore::read_global(cx).mcp_servers() {
            let name = known.name.to_string();
            if !server_names.contains(&name) {
                server_names.push(name);
            }
        }
        if !server.is_empty() && !server_names.iter().any(|name| name == server) {
            server_names.push(server.to_owned());
        }
        let server_label = if server.is_empty() { "Pick a server".to_owned() } else { geometry::title_case(server) };
        let server_select = {
            let doc = doc.clone();
            let id = id.clone();
            let current = server.to_owned();
            let this = this.clone();
            ui::select("flow-mcp-server", server_label, None, &t).on_click(move |event, window, cx| {
                let mut items: Vec<crate::kit::MenuItem> = server_names
                    .iter()
                    .map(|name| {
                        let doc = doc.clone();
                        let id = id.clone();
                        let picked = name.clone();
                        crate::kit::MenuItem::new(geometry::title_case(name)).checked(name == &current).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::McpTool { server, tool, .. } = kind
                                            && *server != picked
                                        {
                                            *server = picked.clone();
                                            tool.clear();
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                if items.is_empty() {
                    items.push(crate::kit::MenuItem::new("No MCP servers configured").disabled(true));
                }
                items.push(crate::kit::MenuItem::separator());
                let this = this.clone();
                items.push(crate::kit::MenuItem::new("Add MCP server…").icon(IconName::Plus).on_select(move |_, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.mcp = Mcp::Idle;
                        cx.emit(InspectorEvent::OpenMcpSettings);
                    });
                }));
                super::open_menu(items, event.position(), 230., window, cx);
            })
        };

        let mut tool_names: Vec<String> = self.mcp.tools(server).iter().map(|known| known.name.clone()).collect();
        if !tool.is_empty() && !tool_names.iter().any(|name| name == tool) {
            tool_names.push(tool.to_owned());
        }
        let tool_label = if tool.is_empty() {
            match &self.mcp {
                Mcp::Idle | Mcp::Loading if !server.is_empty() => "Loading tools…".to_owned(),
                _ => "Pick a tool".to_owned(),
            }
        } else {
            tool.to_owned()
        };
        let tool_select = {
            let doc = doc.clone();
            let id = id.clone();
            let current = tool.to_owned();
            ui::select("flow-mcp-tool", tool_label, None, &t).on_click(move |event, window, cx| {
                let mut items: Vec<crate::kit::MenuItem> = tool_names
                    .iter()
                    .map(|name| {
                        let doc = doc.clone();
                        let id = id.clone();
                        let picked = name.clone();
                        crate::kit::MenuItem::new(name.clone()).checked(name == &current).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::McpTool { tool, .. } = kind {
                                            *tool = picked.clone();
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                if items.is_empty() {
                    items.push(crate::kit::MenuItem::new("No tools available for this server").disabled(true));
                }
                super::open_menu(items, event.position(), 240., window, cx);
            })
        };

        let tool_info = self.mcp.tool(server, tool).cloned();
        let props = schema_props(tool_info.as_ref());
        let keys = arg_keys(tool_info.as_ref(), args);
        let mut args_sec = ui::section("Arguments", None, &t).child(note("String values can use {summary}.", &t));
        for (ix, key) in keys.iter().enumerate() {
            let schema_ty = props.iter().find(|(k, _)| k == key).and_then(|(_, ty)| ty.clone());
            let extra = !props.iter().any(|(k, _)| k == key);
            let value = args.get(key).map(json_text).unwrap_or_default();
            let k_write = key.clone();
            let ty_write = schema_ty.clone();
            let doc_write = doc.clone();
            let id_write = id.clone();
            let write: Write = Rc::new(move |text, cx| {
                let k = k_write.clone();
                let ty = ty_write.clone();
                let _ = doc_write.update(cx, |doc, cx| {
                    doc.update_node(
                        &id_write,
                        Some("mcp-arg"),
                        |kind| {
                            if let NodeKind::McpTool { args, .. } = kind {
                                put_arg(args, &k, &text, ty.as_deref(), extra);
                            }
                        },
                        cx,
                    )
                });
            });
            let state = self.line(owner, format!("mcp-arg:{key}"), &value, "value", write, window, cx);
            let doc_rm = doc.clone();
            let id_rm = id.clone();
            let k_rm = key.clone();
            args_sec = args_sec.child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(86.))
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(key.clone()),
                    )
                    .child(div().flex_1().min_w_0().child(mono_box(&state, &t)))
                    .when(extra, |row| {
                        row.child(
                            div()
                                .id(("flow-mcp-arg-rm", ix))
                                .cursor_pointer()
                                .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                                .on_click(move |_, _, cx| {
                                    let _ = doc_rm.update(cx, |doc, cx| {
                                        doc.update_node(
                                            &id_rm,
                                            None,
                                            |kind| {
                                                if let NodeKind::McpTool { args, .. } = kind {
                                                    args.remove(&k_rm);
                                                }
                                            },
                                            cx,
                                        )
                                    });
                                }),
                        )
                    }),
            );
        }
        // "+ Add argument" input: press Enter to add a new key to `args`.
        let new_arg_key = Key { owner: owner.to_owned(), field: "mcp-new-arg".to_owned() };
        let new_arg = if let Some((state, _, _)) = self.lines.get(&new_arg_key) {
            state.clone()
        } else {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder("+ add argument name, Enter"));
            let doc_add = doc.clone();
            let id_add = id.clone();
            let sub = cx.subscribe_in(&state, window, move |_, state, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let key = state.read(cx).value().trim().to_owned();
                    if !key.is_empty() {
                        state.update(cx, |state, cx| state.set_value(String::new(), window, cx));
                        let _ = doc_add.update(cx, |doc, cx| {
                            doc.update_node(
                                &id_add,
                                None,
                                |kind| {
                                    if let NodeKind::McpTool { args, .. } = kind {
                                        args.entry(key).or_insert_with(|| Json::String(String::new()));
                                    }
                                },
                                cx,
                            )
                        });
                    }
                }
            });
            let noop: Write = Rc::new(|_, _| {});
            self.lines.insert(new_arg_key, (state.clone(), Rc::new(RefCell::new(noop)), sub));
            state
        };
        args_sec = args_sec.child(mono_box(&new_arg, &t));

        let mut out = vec![ui::section("MCP server", None, &t).child(server_select), ui::section("Tool", None, &t).child(tool_select)];
        if let Mcp::Failed(err) = &self.mcp {
            out[0] = std::mem::replace(&mut out[0], div()).child(note(err.clone(), &t));
        }
        out.push(args_sec);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ask_me(
        &mut self,
        node: &Node,
        question: &str,
        answers: AskAnswers,
        choices: &[String],
        wait_mins: Option<u32>,
        if_no_answer: NoAnswer,
        notify: bool,
        owner: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();

        let write_q = self.kind_writer(&id, "question", |kind, text| {
            if let NodeKind::AskMeFirst { question, .. } = kind {
                *question = text;
            }
        });
        let q_state = self.area(owner, "question", question, "What to ask you", write_q, window, cx);
        let q_sec = ui::section("It asks you", None, &t)
            .child(area_box(&q_state, &t))
            .child(note("The run waits here until you answer in the task.", &t));

        let ans_ix = match answers {
            AskAnswers::ApproveChange => 0,
            AskAnswers::Choices => 1,
            AskAnswers::Typed => 2,
        };
        let mut ans_sec = ui::section("Answers", None, &t).child({
            let doc = doc.clone();
            let id = id.clone();
            ui::options("flow-ask-answers", &["Approve / Change", "Choices", "Typed"], ans_ix, &t, move |ix, _, cx| {
                let next = [AskAnswers::ApproveChange, AskAnswers::Choices, AskAnswers::Typed][ix];
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let NodeKind::AskMeFirst { answers, .. } = kind {
                                *answers = next;
                            }
                        },
                        cx,
                    )
                });
            })
        });
        if matches!(answers, AskAnswers::Choices | AskAnswers::Typed) {
            let joined = choices.join(", ");
            let write_c = self.kind_writer(&id, "ask-choices", |kind, text| {
                if let NodeKind::AskMeFirst { choices, .. } = kind {
                    *choices = text.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
                }
            });
            let placeholder = if answers == AskAnswers::Choices { "Option A, Option B" } else { "Optional suggestions, comma-separated" };
            let c_state = self.line(owner, "ask-choices", &joined, placeholder, write_c, window, cx);
            ans_sec =
                ans_sec.child(ui::field_box(&t).h(px(28.)).child(Input::new(&c_state).appearance(false).px_0().py_0().text_size(px(12.5))));
        }

        let wait_text = wait_mins.map(|m| m.to_string()).unwrap_or_default();
        let write_wait = self.kind_writer(&id, "ask-wait", |kind, text| {
            if let NodeKind::AskMeFirst { wait_mins, .. } = kind {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    *wait_mins = None;
                } else if let Ok(mins) = trimmed.parse::<u32>() {
                    *wait_mins = Some(mins.max(1));
                }
            }
        });
        let wait_state = self.line(owner, "ask-wait", &wait_text, "as long as it takes", write_wait, window, cx);
        let mut wait_sec = ui::section("Waiting & notifications", None, &t)
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Wait (minutes)"))
            .child(mono_box(&wait_state, &t));
        if wait_mins.is_some() {
            let doc_na = doc.clone();
            let id_na = id.clone();
            let na_ix = usize::from(if_no_answer == NoAnswer::Approve);
            wait_sec = wait_sec.child(div().text_size(px(11.5)).text_color(t.text_muted).child("If no answer in time")).child(ui::options(
                "flow-ask-no-answer",
                &["Stop the run", "Go on as approved"],
                na_ix,
                &t,
                move |ix, _, cx| {
                    let next = if ix == 1 { NoAnswer::Approve } else { NoAnswer::Stop };
                    let _ = doc_na.update(cx, |doc, cx| {
                        doc.update_node(
                            &id_na,
                            None,
                            |kind| {
                                if let NodeKind::AskMeFirst { if_no_answer, .. } = kind {
                                    *if_no_answer = next;
                                }
                            },
                            cx,
                        )
                    });
                },
            ));
        }
        wait_sec = wait_sec.child({
            let doc = doc.clone();
            let id = id.clone();
            switch_row("flow-ask-notify", "Send system notification", notify, &t, move |on, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let NodeKind::AskMeFirst { notify, .. } = kind {
                                *notify = on;
                            }
                        },
                        cx,
                    )
                });
            })
        });
        vec![q_sec, ans_sec, wait_sec]
    }

    fn render_report(&self, node: &Node, report: &ReportNode, cx: &mut Context<Self>) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();

        let mut places = ui::section("Where the result goes", None, &t).child(
            h_flex()
                .w_full()
                .h(px(24.))
                .px(px(8.))
                .gap(px(7.))
                .rounded(px(6.))
                .bg(t.surface_subtle)
                .child(Icon::new(IconName::MessageSquare).size(px(13.)).text_color(t.text_muted))
                .child(div().flex_1().text_size(px(12.5)).text_color(t.text).child("Task chat"))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child("always")),
        );
        for dest in &report.destinations {
            let state = if !dest.enabled {
                "off".to_owned()
            } else {
                match dest.when {
                    Some(ReportWhen::OnFailure) => "on failure".to_owned(),
                    Some(ReportWhen::OnSuccess) => "on success".to_owned(),
                    Some(ReportWhen::Always) => "always".to_owned(),
                    None => "on".to_owned(),
                }
            };
            places = places.child(
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .child(Icon::new(IconName::LayoutGrid).size(px(13.)).text_color(t.text_muted))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(format!(
                        "{} · {}",
                        geometry::title_case(&dest.server),
                        dest.tool
                    )))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(state)),
            );
        }
        places = places.child(
            h_flex().child(
                ui::outline("flow-open-report-sheet", "Edit destinations…", None, &t)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_report_sheet(cx))),
            ),
        );

        let when = match report.when {
            ReportWhen::Always => 0,
            ReportWhen::OnFailure => 1,
            ReportWhen::OnSuccess => 2,
        };
        let when_sec = ui::section("When", None, &t)
            .child(ui::options("flow-report-when", &["Always", "When it fails", "When it works"], when, &t, move |ix, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        None,
                        |kind| {
                            if let NodeKind::ReportToYou(report) = kind {
                                report.when = [ReportWhen::Always, ReportWhen::OnFailure, ReportWhen::OnSuccess][ix];
                            }
                        },
                        cx,
                    )
                });
            }))
            .child(note("In the task's chat and any enabled external destinations.", &t));
        vec![places, when_sec]
    }

    fn render_check(&mut self, node: &Node, condition: &Condition, owner: &str, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let id = node.id.clone();
        let mut out = Vec::new();
        let selected = condition_index(condition);
        let cond_select = {
            let doc = doc.clone();
            let id = id.clone();
            ui::select("flow-check-cond", CONDITIONS[selected], None, &t).on_click(move |event, window, cx| {
                let items = CONDITIONS
                    .iter()
                    .enumerate()
                    .map(|(ix, label)| {
                        let doc = doc.clone();
                        let id = id.clone();
                        crate::kit::MenuItem::new(*label).checked(ix == selected).on_select(move |_, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::Branch { condition } = kind
                                            && condition_index(condition) != ix
                                        {
                                            *condition = new_condition(ix);
                                        }
                                    },
                                    cx,
                                )
                            });
                        })
                    })
                    .collect();
                super::open_menu(items, event.position(), 180., window, cx);
            })
        };
        out.push(ui::section("Condition", None, &t).child(cond_select));
        match condition {
            Condition::Judge { question, model } => {
                let shown = if model.trim().is_empty() { "@runner".to_owned() } else { model.clone() };
                let (name, logo) = models::label(&shown);
                let bounds = self.model_bounds.clone();
                let select = {
                    let anchor = bounds.clone();
                    let id = id.clone();
                    ui::select("flow-check-model", name, Some(node_card::model_glyph(logo, 13., t.text)), &t)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(InspectorEvent::PickModel { node: id.clone(), anchor: anchor.get() })
                        }))
                        .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
                        .relative()
                };
                out.push(ui::section("Model", None, &t).child(select));
                let write = self.kind_writer(&id, "question", |kind, text| {
                    if let NodeKind::Branch { condition: Condition::Judge { question, .. } } = kind {
                        *question = text;
                    }
                });
                let state = self.area(owner, "question", question, "Complete enough to go on?", write, window, cx);
                out.push(
                    ui::section("It asks", None, &t)
                        .child(area_box(&state, &t))
                        .child(note("yes or no, from what's plugged into it; reason says why.", &t)),
                );
            }
            Condition::Passed => out.push(ui::section("It checks", None, &t).child(note("yes when what's plugged in passed.", &t))),
            Condition::Contains { text } => {
                let write = self.kind_writer(&id, "contains", |kind, value| {
                    if let NodeKind::Branch { condition: Condition::Contains { text } } = kind {
                        *text = value;
                    }
                });
                let state = self.line(owner, "contains", text, "the words to look for", write, window, cx);
                out.push(
                    ui::section("yes when it says", None, &t)
                        .child(ui::field_box(&t).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5)))),
                );
            }
            Condition::Field { path, equals } => {
                let write_path = self.kind_writer(&id, "field-path", |kind, value| {
                    if let NodeKind::Branch { condition: Condition::Field { path, .. } } = kind {
                        *path = value;
                    }
                });
                let path_state = self.line(owner, "field-path", path, "passed", write_path, window, cx);
                let write_eq = self.kind_writer(&id, "field-equals", |kind, value| {
                    if let NodeKind::Branch { condition: Condition::Field { equals, .. } } = kind {
                        *equals = json_value(&value, None);
                    }
                });
                let eq_state = self.line(owner, "field-equals", &condition_field_text(equals), "true", write_eq, window, cx);
                out.push(
                    ui::section("Field check", None, &t)
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Field path"))
                        .child(mono_box(&path_state, &t))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Equals"))
                        .child(mono_box(&eq_state, &t)),
                );
            }
        }
        out
    }

    fn render_trigger(&mut self, node: &Node, owner: &str, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let id = node.id.clone();
        let doc = self.doc.downgrade();
        let mut section = ui::section("Starts", None, &t).child(note(trigger_note(&node.kind), &t));
        match &node.kind {
            NodeKind::OnFileSave { pattern, debounce_ms } => {
                let write = self.kind_writer(&id, "pattern", |kind, text| {
                    if let NodeKind::OnFileSave { pattern, .. } = kind {
                        *pattern = text;
                    }
                });
                let state = self.line(owner, "pattern", pattern, "src/**", write, window, cx);
                let write_db = self.kind_writer(&id, "debounce", |kind, text| {
                    if let NodeKind::OnFileSave { debounce_ms, .. } = kind
                        && let Ok(ms) = text.trim().parse::<u32>()
                    {
                        *debounce_ms = ms;
                    }
                });
                let db_state = self.line(owner, "debounce", &debounce_ms.to_string(), "1000", write_db, window, cx);
                section = section
                    .child(mono_box(&state, &t))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Debounce (ms)"))
                    .child(mono_box(&db_state, &t));
            }
            NodeKind::OnSchedule { schedule } => {
                let (picked, at) = match schedule {
                    Schedule::Daily { at } => (0, at.clone()),
                    Schedule::Weekdays { at } => (1, at.clone()),
                    Schedule::EveryMinutes { minutes } => (2, minutes.to_string()),
                };
                {
                    let doc = doc.clone();
                    let id = id.clone();
                    section = section.child(ui::options(
                        "flow-schedule",
                        &["Every day", "Weekdays", "Every N minutes"],
                        picked,
                        &t,
                        move |ix, _, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::OnSchedule { schedule } = kind {
                                            *schedule = reschedule(schedule, ix);
                                        }
                                    },
                                    cx,
                                )
                            });
                        },
                    ));
                }
                let write = self.kind_writer(&id, "schedule", |kind, text| {
                    if let NodeKind::OnSchedule { schedule } = kind {
                        match schedule {
                            Schedule::Daily { at } | Schedule::Weekdays { at } => *at = text,
                            Schedule::EveryMinutes { minutes } => {
                                if let Ok(value) = text.trim().parse() {
                                    *minutes = value;
                                }
                            }
                        }
                    }
                });
                let state = self.line(owner, "schedule", &at, "09:00", write, window, cx);
                section = section.child(
                    ui::field_box(&t).w(px(120.)).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))),
                );
            }
            NodeKind::OnPrComment { filter } => {
                let picked = match filter {
                    PrCommentFilter::Mentions => 0,
                    PrCommentFilter::Any => 1,
                    PrCommentFilter::Label { .. } => 2,
                };
                {
                    let doc = doc.clone();
                    let id = id.clone();
                    section = section.child(ui::options(
                        "flow-pr-filter",
                        &["Mentions you", "Any comment", "With a label"],
                        picked,
                        &t,
                        move |ix, _, cx| {
                            let _ = doc.update(cx, |doc, cx| {
                                doc.update_node(
                                    &id,
                                    None,
                                    |kind| {
                                        if let NodeKind::OnPrComment { filter } = kind {
                                            *filter = match ix {
                                                0 => PrCommentFilter::Mentions,
                                                1 => PrCommentFilter::Any,
                                                _ => PrCommentFilter::Label { label: "dove".to_owned() },
                                            };
                                        }
                                    },
                                    cx,
                                )
                            });
                        },
                    ));
                }
                // Which label: "dove" until it's changed.
                if let PrCommentFilter::Label { label } = filter {
                    let write = self.kind_writer(&id, "pr-label", |kind, text| {
                        if let NodeKind::OnPrComment { filter: PrCommentFilter::Label { label } } = kind {
                            *label = text;
                        }
                    });
                    let state = self.line(owner, "pr-label", label, "dove", write, window, cx);
                    section = section
                        .child(ui::field_box(&t).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))));
                }
            }
            NodeKind::OnMerge { branch } | NodeKind::OnPullRequest { branch } => {
                let write = self.kind_writer(&id, "branch", |kind, text| {
                    if let NodeKind::OnMerge { branch } | NodeKind::OnPullRequest { branch } = kind {
                        *branch = (!text.trim().is_empty()).then_some(text);
                    }
                });
                let state = self.line(owner, "branch", branch.as_deref().unwrap_or(""), "any branch", write, window, cx);
                section = section.child(mono_box(&state, &t));
            }
            NodeKind::OnIssue { label } => {
                let write = self.kind_writer(&id, "label", |kind, text| {
                    if let NodeKind::OnIssue { label } = kind {
                        *label = (!text.trim().is_empty()).then_some(text);
                    }
                });
                let state = self.line(owner, "label", label.as_deref().unwrap_or(""), "any label", write, window, cx);
                section = section
                    .child(ui::field_box(&t).h(px(28.)).child(Input::new(&state).appearance(false).px_0().py_0().text_size(px(12.5))));
            }
            _ => {}
        }
        section
    }

    // A team.

    /// The team `swarm` (inside it, or its node selected: `node`).
    fn render_team(&mut self, swarm_id: SwarmId, node: Option<Node>, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let flow = self.doc.read(cx).flow().clone();
        let Some(swarm) = flow.swarms.get(&swarm_id).cloned() else { return v_flex() };
        let owner = format!("team:{swarm_id}");
        // The team node: selected here, or the one the scope entered.
        let (team_node, team_scope) = match node {
            Some(node) => (Some(node), self.doc.read(cx).scope().to_vec()),
            None => {
                let scope = self.doc.read(cx).scope().to_vec();
                let parent = scope[..scope.len().saturating_sub(1)].to_vec();
                let node = scope.last().and_then(|id| edit::graph(&flow, &parent).and_then(|graph| graph.node(id)).cloned());
                (node, parent)
            }
        };
        let color = team_node.as_ref().map_or(NodeColor::Blue, geometry::node_color);
        let write_name: Write = {
            let doc = doc.clone();
            let swarm_id = swarm_id.clone();
            Rc::new(move |text, cx| {
                let _ = doc.update(cx, |doc, cx| doc.rename_swarm(&swarm_id, text, cx));
            })
        };
        let set_color: Rc<dyn Fn(NodeColor, &mut App)> = {
            let doc = doc.clone();
            let team_node = team_node.clone();
            Rc::new(move |color, cx| {
                let Some(before) = team_node.clone() else { return };
                let after = Node { color: Some(color), ..before.clone() };
                let scope = team_scope.clone();
                let _ = doc.update(cx, |doc, cx| doc.apply(Edit::PutNode { scope, before, after }, cx));
            })
        };
        let head = self.render_head(&owner, IconName::Bot, color, &swarm.name, set_color, write_name, window, cx);
        let put = {
            let doc = doc.clone();
            let swarm_id = swarm_id.clone();
            Rc::new(move |change: &dyn Fn(&mut Swarm), cx: &mut App| {
                let _ = doc.update(cx, |doc, cx| doc.put_swarm(&swarm_id, change, cx));
            })
        };

        let how = ui::section("How it works", None, &t).child(
            div()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(t.text_muted)
                .child("The Lead reads the request, decides which member does what, and can ask them as many times as it needs. Members only answer the Lead, or each other if you let them."),
        );

        let mut members = ui::section("Members", None, &t);
        for (ix, member) in geometry::swarm_members(&swarm).into_iter().enumerate() {
            let Some(agent) = member.kind.agent() else { continue };
            let (model, logo) = models::label(&agent.model);
            let copies = agent.limits.copies.max(1);
            let doc = doc.clone();
            let member_id = member.id.clone();
            let inside = self.doc.read(cx).scope_swarm().as_ref() == Some(&swarm_id);
            let enter = team_node.as_ref().map(|node| node.id.clone());
            members = members.child(
                h_flex()
                    .id(("flow-member", ix))
                    .w_full()
                    .h(px(27.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .bg(t.surface_subtle)
                    .cursor_pointer()
                    .child(ui::dot(hue(geometry::node_color(member), &t)))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, member)))
                    .child(node_card::model_glyph(logo, 12., t.text_secondary))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(model))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if copies > 1 {
                        format!("up to {copies}")
                    } else {
                        "1".to_owned()
                    }))
                    .on_click(move |_, _, cx| {
                        let member_id = member_id.clone();
                        let enter = enter.clone();
                        let _ = doc.update(cx, |doc, cx| {
                            if !inside && let Some(enter) = &enter {
                                doc.enter(enter, cx);
                            }
                            doc.select(Selection::node(member_id), cx);
                        });
                    }),
            );
        }
        {
            let doc = doc.clone();
            let enter = team_node.as_ref().map(|node| node.id.clone());
            let swarm_id = swarm_id.clone();
            members = members.child(ui::add_link("flow-add-member", "Add a member", &t).on_click(move |_, _, cx| {
                let _ = doc.update(cx, |doc, cx| {
                    if doc.scope_swarm().as_ref() != Some(&swarm_id)
                        && let Some(enter) = &enter
                    {
                        doc.enter(enter, cx);
                    }
                    doc.add_member(None, cx);
                });
            }));
        }

        let gets = {
            let put = put.clone();
            ui::section("Members get", None, &t)
                .child(ui::options(
                    "flow-members-get",
                    &["Only what the Lead sends", "Also the request"],
                    usize::from(swarm.members_get_request),
                    &t,
                    move |ix, _, cx| put(&|swarm: &mut Swarm| swarm.members_get_request = ix == 1, cx),
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(16.))
                        .text_color(t.text_muted)
                        .child("Members never see each other's work unless the Lead passes it on."),
                )
        };

        let questions = swarm.questions;
        let spend = swarm.spend;
        let limits = {
            let up_q = put.clone();
            let up_s = put.clone();
            ui::section("Limits", None, &t)
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(div().text_size(px(12.5)).text_color(t.text).child("Questions to members"))
                        .child(div().flex_1())
                        .child(ui::stepper(
                            "flow-team-questions",
                            questions.map_or("any".to_owned(), |n| n.to_string()),
                            "at most",
                            &t,
                            move |up, _, cx| {
                                let next = step_count(questions, up);
                                up_q(&move |swarm: &mut Swarm| swarm.questions = next, cx)
                            },
                        )),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(div().text_size(px(12.5)).text_color(t.text).child("Spend per run"))
                        .child(div().flex_1())
                        .child(ui::stepper(
                            "flow-team-spend",
                            spend.map_or("any".to_owned(), ui::money),
                            "at most",
                            &t,
                            move |up, _, cx| {
                                let next = step_money(spend, up);
                                up_s(&move |swarm: &mut Swarm| swarm.spend = next, cx)
                            },
                        )),
                )
        };

        let saved = teams::is_saved(&swarm.name);
        let reuse = {
            let swarm = swarm.clone();
            let this = cx.entity().downgrade();
            v_flex()
                .w_full()
                .gap(px(8.))
                .px(px(14.))
                .py(px(12.))
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Reuse"))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(2.))
                                .child(div().text_size(px(12.5)).text_color(t.text).child("Save as a team you can reuse"))
                                .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Shows up under Team in Add a node")),
                        )
                        .child(crate::kit::toggle("flow-team-reuse", saved, &t, move |on, _, cx| {
                            let result = if on { teams::save(&swarm) } else { teams::remove(&swarm.name) };
                            if let Err(err) = result {
                                let _ = this.update(cx, |_, cx| {
                                    cx.emit(InspectorEvent::Notice(format!("The team couldn't be saved: {err}").into()))
                                });
                            }
                            cx.refresh_windows();
                        })),
                )
        };

        v_flex().w_full().child(head).child(how).child(members).child(gets).child(limits).child(reuse)
    }

    // A single selected wire.

    fn render_wire(&self, wire: Wire, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let doc_read = self.doc.read(cx);
        let flow = doc_read.flow();
        let graph = doc_read.graph();
        let (title, icon, color) = if geometry::is_talk(&wire) {
            ("Can talk", IconName::MessageCircle, t.flow.talk)
        } else if geometry::is_ask(&wire) {
            ("Can ask", IconName::Reply, t.flow.ask)
        } else {
            match wire.kind {
                WireKind::RunsNext => ("Runs next", IconName::ArrowRight, t.flow.exec),
                WireKind::HandsWorkTo => ("Hands work to", IconName::Send, t.flow.delegate),
                WireKind::Results => ("Results", IconName::CornerDownRight, t.flow.pin_text),
                WireKind::CanTalk => ("Can talk", IconName::MessageCircle, t.flow.talk),
            }
        };
        let doc = self.doc.downgrade();
        let end_row = |id_str: &'static str, label: &'static str, end: &dove_flow::model::PortRef| {
            let node = graph.node(&end.node);
            let name = node.map_or_else(|| end.node.to_string(), |n| geometry::node_title(&flow.swarms, n));
            let port = node.and_then(|n| ports::find(&n.kind, &flow.swarms, &end.port)).map_or_else(|| end.port.to_string(), |p| p.label);
            let target = end.node.clone();
            let doc = doc.clone();
            let hover = t.hover_bg;
            h_flex()
                .id(id_str)
                .w_full()
                .h(px(28.))
                .px(px(8.))
                .gap(px(8.))
                .rounded(px(6.))
                .bg(t.surface_subtle)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, _, cx| {
                    let _ = doc.update(cx, |doc, cx| doc.select(Selection::node(target.clone()), cx));
                })
                .child(div().w(px(36.)).flex_none().text_size(px(11.5)).text_color(t.text_muted).child(label))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(port))
        };

        let head = h_flex()
            .w_full()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex_none()
                    .size(px(28.))
                    .rounded(px(7.))
                    .bg(with_alpha(color, 0x26))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(14.)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child("Wire")),
            )
            .child(ui::outline("flow-wire-delete", "Delete", Some(IconName::Trash), &t).on_click({
                let doc = doc.clone();
                move |_, _, cx| {
                    let _ = doc.update(cx, |doc, cx| doc.delete_selection(cx));
                }
            }));

        let wire_problems: Vec<dove_flow::Problem> = doc_read.wire_problems(&wire.id).into_iter().cloned().collect();
        let mut out = v_flex().w_full().child(head);
        if !wire_problems.is_empty() {
            out = out.child(problems_section("Problems", &wire_problems, false, None, &t));
        }
        out = out.child(ui::section("Connects", None, &t).child(end_row("flow-wire-from", "From", &wire.from)).child(end_row(
            "flow-wire-to",
            "To",
            &wire.to,
        )));

        if geometry::is_ask(&wire) || geometry::is_talk(&wire) || wire.retry.is_some() {
            let summary = if geometry::is_ask(&wire) {
                let ask = wire.ask.clone().unwrap_or_default();
                let both = if ask.both_ways { " · both ways" } else { "" };
                format!("Up to {}× per run{both}", ask.max)
            } else if let Some(retry) = wire.retry {
                format!("Retry loop: at most {retry}×")
            } else {
                "Agents can message each other directly on the bus.".to_owned()
            };
            let wire_id = wire.id.clone();
            out = out.child(ui::section("Settings", None, &t).child(note(summary, &t)).child(h_flex().child(
                ui::outline("flow-wire-edit", "Edit wire…", None, &t).on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                    cx.emit(InspectorEvent::EditWire { wire: wire_id.clone(), at: event.position() });
                })),
            )));
        }
        out
    }

    // Multiple nodes or wires selected.

    fn render_many(&self, selection: Selection, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let doc = self.doc.downgrade();
        let nodes = selection.nodes.len();
        let wires = selection.wires.len();
        let title = match (nodes, wires) {
            (n, 0) => format!("{n} nodes selected"),
            (0, w) => format!("{w} wires selected"),
            (n, w) => format!("{n} nodes, {w} wires"),
        };
        let mut actions = v_flex().w_full().gap(px(8.));
        if nodes > 0 {
            let doc_dup = doc.clone();
            actions = actions.child(ui::outline("flow-many-dup", "Duplicate", Some(IconName::Copy), &t).on_click(move |_, _, cx| {
                let _ = doc_dup.update(cx, |doc, cx| doc.duplicate(cx));
            }));
        }
        if nodes >= 2 {
            let doc_team = doc.clone();
            let this = cx.entity().downgrade();
            actions =
                actions.child(ui::outline("flow-many-team", "Collapse into team", Some(IconName::Bot), &t).on_click(move |_, _, cx| {
                    let result = doc_team.update(cx, |doc, cx| doc.make_swarm(true, cx));
                    if let Ok(Err(err)) = result {
                        let _ = this.update(cx, |_, cx| cx.emit(InspectorEvent::Notice(err.into())));
                    }
                }));
        }
        let doc_del = doc.clone();
        actions = actions.child(ui::outline("flow-many-del", "Delete selection", Some(IconName::Trash), &t).on_click(move |_, _, cx| {
            let _ = doc_del.update(cx, |doc, cx| doc.delete_selection(cx));
        }));

        v_flex()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .h(px(TABS_H))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title)),
            )
            .child(ui::section("Selection", None, &t).child(actions))
    }

    // Nothing selected.

    fn render_flow(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let catalog = models::catalog();
        let uses = models::uses(flow, &catalog);
        let now: f64 = uses.iter().map(|model| model.cost).sum();
        let before = doc.ai().map(|ai| models::uses(&ai.before, &catalog).iter().map(|model| model.cost).sum::<f64>());
        let mut list =
            v_flex().w_full().gap(px(4.)).px(px(14.)).py(px(12.)).border_b_1().border_color(t.border_subtle).child(ui::caps("MODELS", &t));
        for model in &uses {
            list = list.child(
                h_flex()
                    .w_full()
                    .py(px(4.))
                    .gap(px(7.))
                    .child(node_card::model_glyph(model.logo, 13., t.text))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(model.name.clone()))
                    .when(model.logo.is_none() && !model.provider.is_empty(), |row| {
                        row.child(div().text_size(px(11.5)).text_color(t.text_muted).child(model.provider.clone()))
                    })
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if model.nodes == 1 {
                        "1 node".to_owned()
                    } else {
                        format!("{} nodes", model.nodes)
                    }))
                    .child(
                        div().w(px(44.)).flex().justify_end().text_size(px(11.5)).text_color(t.text_secondary).child(ui::money(model.cost)),
                    ),
            );
        }
        if uses.is_empty() {
            list = list.child(div().py(px(4.)).text_size(px(12.)).text_color(t.text_muted).child("No node runs on a model yet."));
        }
        list = list.child(
            h_flex()
                .w_full()
                .pt(px(8.))
                .mt(px(4.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(12.5)).text_color(t.text).child("About a run"))
                .child(div().flex_1())
                .map(|row| match before {
                    Some(before) if (before - now).abs() >= 0.005 => row
                        .child(div().text_size(px(12.5)).text_color(t.text_muted).child(ui::money(before)))
                        .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(ui::money(now))),
                    _ => row.child(div().text_size(px(12.5)).text_color(t.text_muted).child(ui::money(now))),
                }),
        );
        let mut talk = v_flex()
            .w_full()
            .gap(px(6.))
            .px(px(14.))
            .py(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(ui::caps("WHO TALKS TO WHOM", &t));
        let graph = &flow.graph;
        let mut any = false;
        if flow.talk == TalkMode::Open {
            talk = talk.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(t.text_secondary)
                    .child("Open talk: every agent in the run can message every other."),
            );
        }
        for wire in graph.wires.iter().filter(|wire| geometry::is_ask(wire) || geometry::is_talk(wire)) {
            let (Some(asker), Some(asked)) = (graph.node(&wire.from.node), graph.node(&wire.to.node)) else { continue };
            any = true;
            if geometry::is_talk(wire) {
                let self_loop = wire.from.node == wire.to.node;
                talk = talk.child(
                    h_flex()
                        .gap(px(6.))
                        .child(ui::dot(hue(geometry::node_color(asker), &t)))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, asker)))
                        .child(Icon::new(IconName::MessageCircle).size(px(13.)).text_color(t.flow.talk))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if self_loop {
                            "copies can talk"
                        } else {
                            "can talk"
                        }))
                        .when(!self_loop, |row| {
                            row.child(ui::dot(hue(geometry::node_color(asked), &t)))
                                .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, asked)))
                        }),
                );
            } else {
                let both = wire.ask.as_ref().is_some_and(|ask| ask.both_ways);
                talk = talk.child(
                    h_flex()
                        .gap(px(6.))
                        .child(ui::dot(hue(geometry::node_color(asker), &t)))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, asker)))
                        .child(Icon::new(IconName::Reply).size(px(13.)).text_color(t.text_muted))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if both { "ask each other" } else { "can ask" }))
                        .child(ui::dot(hue(geometry::node_color(asked), &t)))
                        .child(div().text_size(px(12.5)).text_color(t.text).child(geometry::node_title(&flow.swarms, asked))),
                );
            }
        }
        if !any && flow.talk == TalkMode::Wired {
            talk = talk
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("Nobody asks or talks to anyone: each agent works alone."));
        }
        let all_problems: Vec<dove_flow::Problem> = doc.problems().cloned().collect();
        let can_safe = doc.can_make_safe();
        let flow_problems = (!all_problems.is_empty())
            .then(|| problems_section("PROBLEMS", &all_problems, true, can_safe.then(|| self.make_safe_cb(cx)), &t));
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .h(px(TABS_H))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("This flow"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("select a node to edit it")),
            )
            .child(list)
            .child(talk)
            .children(flow_problems)
    }

    fn make_safe_cb(&self, cx: &Context<Self>) -> Rc<dyn Fn(&mut App)> {
        let doc = self.doc.clone();
        let weak = cx.entity().downgrade();
        Rc::new(move |cx: &mut App| {
            let result = doc.update(cx, |doc, cx| doc.make_safe(cx));
            let msg = match result {
                Ok(note) => note,
                Err(err) => err,
            };
            let _ = weak.update(cx, |_, cx| cx.emit(InspectorEvent::Notice(msg.into())));
        })
    }

    #[cfg(automation)]
    pub fn automation_state(&self, cx: &App) -> serde_json::Value {
        serde_json::json!({
            "fields": self.lines.keys().map(|key| format!("{}.{}", key.owner, key.field)).chain(self.areas.keys().map(|key| format!("{}.{}", key.owner, key.field))).collect::<Vec<_>>(),
            "selection": self.doc.read(cx).selection().single_node().map(|id| id.to_string()),
        })
    }
}

/// One removable chip in an agent's "Can use" section.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ToolGrantChip {
    AllMcp,
    McpServer { name: String, count: Option<usize> },
    Builtin(Builtin),
}

impl ToolGrantChip {
    fn label(&self) -> String {
        match self {
            ToolGrantChip::AllMcp => geometry::ToolChip::Server("all MCP".to_owned(), None).label(),
            ToolGrantChip::McpServer { name, count } => geometry::ToolChip::Server(name.clone(), *count).label(),
            ToolGrantChip::Builtin(builtin) => geometry::builtin_word(*builtin).to_owned(),
        }
    }

    fn id_suffix(&self) -> String {
        match self {
            ToolGrantChip::AllMcp => "all-mcp".to_owned(),
            ToolGrantChip::McpServer { name, .. } => format!("mcp-{name}"),
            ToolGrantChip::Builtin(builtin) => format!("builtin-{builtin:?}"),
        }
    }
}

/// The agent's granted tools as removable chips: MCP grants first, then built-ins.
fn grant_chips(tools: &ToolGrants) -> Vec<ToolGrantChip> {
    let mut chips = match &tools.mcp {
        McpGrants::All => vec![ToolGrantChip::AllMcp],
        McpGrants::Some(servers) => servers
            .iter()
            .map(|(name, grant)| {
                let count = match grant {
                    McpGrant::All => None,
                    McpGrant::Only(only) => Some(only.len()),
                };
                ToolGrantChip::McpServer { name: name.clone(), count }
            })
            .collect(),
    };
    chips.extend(tools.builtin.iter().copied().map(ToolGrantChip::Builtin));
    chips
}

/// Remove one tool chip's grant from `tools`.
fn remove_tool_grant(tools: &mut ToolGrants, chip: &ToolGrantChip) {
    match chip {
        ToolGrantChip::AllMcp => tools.mcp = McpGrants::default(),
        ToolGrantChip::McpServer { name, .. } => {
            if let McpGrants::Some(grants) = &mut tools.mcp {
                grants.remove(name);
            }
        }
        ToolGrantChip::Builtin(builtin) => {
            tools.builtin.remove(builtin);
        }
    }
}

/// The next count a stepper gives (`None`: no limit; − from 1 lifts it).
fn step_count(now: Option<u16>, up: bool) -> Option<u16> {
    match (now, up) {
        (None, true) => Some(1),
        (None, false) => None,
        (Some(1), false) => None,
        (Some(n), true) => Some(n.saturating_add(1)),
        (Some(n), false) => Some(n.saturating_sub(1)),
    }
}

/// `schedule` as the schedule kind `ix` (every day, weekdays, every N
/// minutes), keeping its time of day or its minutes.
fn reschedule(schedule: &Schedule, ix: usize) -> Schedule {
    let at = match schedule {
        Schedule::Daily { at } | Schedule::Weekdays { at } => at.clone(),
        Schedule::EveryMinutes { .. } => "09:00".to_owned(),
    };
    match (ix, schedule) {
        (0, _) => Schedule::Daily { at },
        (1, _) => Schedule::Weekdays { at },
        (_, Schedule::EveryMinutes { minutes }) => Schedule::EveryMinutes { minutes: *minutes },
        _ => Schedule::EveryMinutes { minutes: 60 },
    }
}

/// The next amount a money stepper gives: 5¢ steps; − from 5¢ lifts it.
pub fn step_money(now: Option<f64>, up: bool) -> Option<f64> {
    let cents = now.map(|usd| (usd * 100.).round() as i64);
    match (cents, up) {
        (None, true) => Some(0.05),
        (None, false) => None,
        (Some(c), false) if c <= 5 => None,
        (Some(c), up) => Some((((c / 5) * 5 + if up { 5 } else { -5 }) as f64) / 100.),
    }
}

fn problems_section(
    heading: &'static str,
    problems: &[dove_flow::Problem],
    jump: bool,
    make_safe: Option<Rc<dyn Fn(&mut App)>>,
    t: &Tokens,
) -> Div {
    let has_safety = problems.iter().any(|p| p.code.starts_with('V'));
    let title_el: AnyElement = if heading.chars().all(|c| !c.is_lowercase()) {
        ui::caps(heading, t).into_any_element()
    } else {
        div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(heading).into_any_element()
    };
    let head_row = h_flex().w_full().items_center().gap(px(6.)).child(title_el).child(div().flex_1()).when_some(
        has_safety.then_some(make_safe).flatten(),
        |row, fix| {
            let id = if heading.chars().all(|c| !c.is_lowercase()) { "flow-make-safe" } else { "flow-node-make-safe" };
            row.child(
                h_flex()
                    .id(id)
                    .flex_none()
                    .h(px(21.))
                    .px(px(7.))
                    .gap(px(4.))
                    .rounded(px(5.))
                    .bg(with_alpha(t.green, 0x20))
                    .border_1()
                    .border_color(with_alpha(t.green, 0x55))
                    .cursor_pointer()
                    .child(Icon::new(IconName::ShieldCheck).size(px(12.)).text_color(t.green))
                    .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child("Make safe ($0)"))
                    .on_click(move |_, _, cx| fix(cx)),
            )
        },
    );
    let mut sec = v_flex().w_full().gap(px(6.)).px(px(14.)).py(px(12.)).border_b_1().border_color(t.border_subtle).child(head_row);
    for (ix, problem) in problems.iter().enumerate() {
        let color = if problem.severity == dove_flow::Severity::Error { t.red } else { t.yellow };
        let target = jump.then(|| problem.at.first().cloned()).flatten();
        let hover = t.hover_bg;
        let row = h_flex()
            .id(("flow-insp-problem", ix))
            .w_full()
            .items_start()
            .gap(px(7.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(with_alpha(color, 0x16))
            .child(Icon::new(IconName::TriangleAlert).flex_none().size(px(13.)).text_color(color))
            .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(16.)).text_color(t.text).child(problem.message.clone()))
            .when_some(target, |row, target| {
                row.cursor_pointer().hover(move |style| style.bg(hover)).on_click(move |_, _, cx| {
                    super::reveal_target(target.clone(), cx);
                })
            });
        sec = sec.child(row);
    }
    sec
}

fn note(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(text.into())
}

fn area_box(state: &Entity<TextareaState>, t: &Tokens) -> Div {
    div()
        .w_full()
        // The textarea pads its words by 5 too: 10 in all, as the design.
        .px(px(5.))
        .py(px(8.))
        .rounded(px(7.))
        .bg(t.input_bg)
        .border_1()
        .border_color(t.border_default)
        .child(Textarea::new(state).appearance(false).xsmall().text_size(px(12.)))
}

fn mono_box(state: &Entity<InputState>, t: &Tokens) -> Div {
    ui::field_box(t)
        .h(px(28.))
        .font_family(t.mono_font.clone())
        .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(11.5)))
}

fn switch_row(id: &'static str, label: &'static str, on: bool, t: &Tokens, flip: impl Fn(bool, &mut Window, &mut App) + 'static) -> Div {
    h_flex()
        .w_full()
        .gap(px(8.))
        .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(label))
        .child(div().flex_1())
        .child(crate::kit::toggle(id, on, t, flip))
}

impl Render for Inspector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let doc = self.doc.read(cx);
        let selection = doc.selection().clone();
        let selected_node = selection.single_node().and_then(|id| doc.node(id)).cloned();
        let selected_wire = selection.single_wire().and_then(|id| doc.wire(id)).cloned();
        let scope_swarm = doc.scope_swarm();
        if selected_node.as_ref().is_some_and(|node| matches!(node.kind, NodeKind::McpTool { .. } | NodeKind::ReportToYou(_))) {
            self.ensure_mcp(cx);
        }
        let body = match (selected_node.clone(), selected_wire, scope_swarm) {
            (Some(node), _, _) => self.render_node(node, window, cx),
            (None, Some(wire), _) => self.render_wire(wire, cx),
            (None, None, _) if !selection.is_empty() => self.render_many(selection, cx),
            (None, None, Some(swarm)) => self.render_team(swarm, None, window, cx),
            (None, None, None) => self.render_flow(cx),
        };
        let sheet = if let Some(sheet) = &self.tools_sheet {
            let info = {
                let read = self.doc.read(cx);
                read.node(&sheet.node).and_then(|node| {
                    let agent = node.kind.agent()?.clone();
                    let name = geometry::node_title(&read.flow().swarms, node);
                    Some((agent, name))
                })
            };
            info.map(|(agent, name)| tools_sheet::render(sheet, &agent, &name, &self.mcp, self.doc.downgrade(), cx))
        } else if self.report_open
            && let Some(node) = &selected_node
            && let NodeKind::ReportToYou(report) = &node.kind
        {
            let id = node.id.clone();
            let report = report.clone();
            Some(report_sheet::render(self, &id, &report, window, cx))
        } else {
            None
        };
        div()
            .relative()
            .flex_none()
            .w(px(RIGHT_W))
            .h_full()
            .child(v_flex().id("flow-details").size_full().bg(t.chrome_bg).overflow_y_scroll().child(body))
            .children(sheet)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn steppers_lift_the_limit_below_their_smallest_step() {
        assert_eq!(step_count(None, true), Some(1));
        assert_eq!(step_count(Some(1), false), None);
        assert_eq!(step_count(Some(12), true), Some(13));
        assert_eq!(step_money(None, true), Some(0.05));
        assert_eq!(step_money(Some(0.05), false), None);
        assert_eq!(step_money(Some(0.30), true), Some(0.35));
        assert_eq!(step_money(Some(0.33), false), Some(0.25));
    }

    #[test]
    fn changing_a_schedule_keeps_its_time() {
        let daily = Schedule::Daily { at: "14:30".to_owned() };
        assert_eq!(reschedule(&daily, 1), Schedule::Weekdays { at: "14:30".to_owned() });
        assert_eq!(reschedule(&daily, 0), daily);
        let hourly = Schedule::EveryMinutes { minutes: 15 };
        assert_eq!(reschedule(&hourly, 2), hourly);
        assert_eq!(reschedule(&hourly, 0), Schedule::Daily { at: "09:00".to_owned() });
        assert_eq!(reschedule(&daily, 2), Schedule::EveryMinutes { minutes: 60 });
        // A count of 0 stays 0 on −.
        assert_eq!(step_count(Some(0), false), Some(0));
    }

    #[test]
    fn removing_tool_chips_clears_builtin_server_and_all_mcp_grants() {
        let mut tools = ToolGrants {
            builtin: [Builtin::Terminal, Builtin::EditFiles].into(),
            mcp: McpGrants::Some(
                [("ida".to_owned(), McpGrant::All), ("windbg".to_owned(), McpGrant::Only(["read".to_owned(), "bp".to_owned()].into()))]
                    .into(),
            ),
        };
        let chips = grant_chips(&tools);
        assert_eq!(chips.iter().map(ToolGrantChip::label).collect::<Vec<_>>(), vec!["IDA", "Windbg · 2", "Terminal", "Edit files"]);

        remove_tool_grant(&mut tools, &ToolGrantChip::McpServer { name: "ida".to_owned(), count: None });
        assert_eq!(tools.mcp, McpGrants::Some([("windbg".to_owned(), McpGrant::Only(["read".to_owned(), "bp".to_owned()].into()))].into()));

        remove_tool_grant(&mut tools, &ToolGrantChip::Builtin(Builtin::Terminal));
        assert_eq!(tools.builtin, [Builtin::EditFiles].into());

        tools.mcp = McpGrants::All;
        assert_eq!(grant_chips(&tools)[0], ToolGrantChip::AllMcp);
        assert_eq!(grant_chips(&tools)[0].label(), "All MCP");
        remove_tool_grant(&mut tools, &ToolGrantChip::AllMcp);
        assert_eq!(tools.mcp, McpGrants::default());
    }

    #[test]
    fn json_fields_store_numbers_and_strings() {
        assert_eq!(json_value("3", None), Json::from(3));
        assert_eq!(json_value("3", Some("string")), Json::String("3".into()));
        assert_eq!(json_value("{summary}", None), Json::String("{summary}".into()));
        assert_eq!(json_text(&Json::String("#eng".into())), "#eng");
        assert_eq!(condition_field_text(&Json::Null), "null");
        let mut args = Map::new();
        // Optional non-string MCP arg removes whitespace-only input; custom (keep_empty) preserves the key.
        put_arg(&mut args, "limit", "   ", Some("integer"), false);
        assert!(!args.contains_key("limit"));
        put_arg(&mut args, "custom", "", None, true);
        assert_eq!(args.get("custom"), Some(&Json::String(String::new())));
    }

    #[test]
    fn shrinking_parallel_lanes_moves_or_removes_wires_in_one_undoable_edit() {
        let mut flow = dove_flow::default_flow(&[], false);
        let end = |(node, port): (&str, &str)| dove_flow::model::PortRef { node: NodeId::new(node), port: PortId::new(port) };
        let w = |id: &str, from: (&str, &str), to: (&str, &str)| Wire::new(WireId::new(id), WireKind::HandsWorkTo, end(from), end(to));
        flow.graph = dove_flow::model::Graph {
            nodes: vec![
                Node::new(NodeId::new("p"), [0., 0.], NodeKind::Parallel { lanes: 3 }),
                Node::new(NodeId::new("x"), [100., 0.], NodeKind::Agent(AgentNode::default())),
                Node::new(NodeId::new("z"), [100., 200.], NodeKind::Agent(AgentNode::default())),
            ],
            wires: vec![w("w1", ("p", "a"), ("x", "task")), w("w3", ("p", "c"), ("z", "task"))],
            comments: Vec::new(),
        };
        let edit = port_count_edit(&flow, &[], &NodeId::new("p"), 2).unwrap();
        let mut after = flow.clone();
        edit.apply(&mut after);
        assert_eq!(after.graph.node(&NodeId::new("p")).unwrap().kind, NodeKind::Parallel { lanes: 2 });
        assert_eq!(after.graph.wire(&WireId::new("w3")).unwrap().from.port.as_str(), "b");
        let mut undone = after.clone();
        edit.inverse().apply(&mut undone);
        assert_eq!(undone, flow);
    }
}
