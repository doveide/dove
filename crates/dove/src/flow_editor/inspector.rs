//! The inspector (flock-flow-editor.png, right): the selected node's
//! fields per kind, a selected wire's, or with nothing selected the flow's
//! own settings. Every field commits to the [`FlowDoc`] as it changes:
//! typing joins one undo step per field ([`FlowDoc::update_node`]'s typing
//! key), clicks are a step each. The fields follow the doc back (undo,
//! another selection) without ever resetting the field being typed into
//! while what it says still means what the doc holds.
//!
//! An agent's Tools chips open the tools sheet ([`super::tools_sheet`]) and
//! a selected Report node the Report to you sheet ([`super::report_sheet`]):
//! cards floating over the canvas against this column's left edge, as wide
//! as the design draws them; Esc, their back arrow or a click outside closes them.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{
    ModelInfo,
    native::{self, McpServerTools, McpToolInfo},
};
use dove_flow::{
    Problem, Severity,
    model::{
        AgentNode, Builtin, CommitMessage, Condition, Effort, Flow, GuardRef, McpGrants, MergeMode, Node, NodeId, NodeKind,
        PortId, PrCommentFilter, ReportNode, ReportWhen, Schedule, SwarmId, TalkMode, Wire, WireKind,
    },
    ports,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value as Json};

use super::{
    doc::{DocEvent, FlowDoc, Selection},
    edit::{self, Edit, FlowMeta},
    geometry::{self, Group},
    node_card::{group_colors, kind_glyph},
    report_sheet,
    tools_sheet::{self, ToolsSheet},
};
use crate::{
    chrome::{
        model_picker::{ModelPicker, ModelPickerEvent},
        provider_logo,
    },
    guards::GuardLibrary,
    theme::{Tokens, tokens},
};

pub const INSPECTOR_W: f32 = 340.;
/// The column's side padding (the design's 18px).
pub(super) const PAD: f32 = 18.;
/// A full-width field (Role name, Model).
pub(super) const FIELD_H: f32 = 34.;
/// A field at the end of a row (Copies at once, the menus in rows).
pub(super) const ROW_FIELD_H: f32 = 30.;
pub(super) const TEXT: f32 = 13.;
pub(super) const SMALL: f32 = 12.5;
const NUMBER_W: f32 = 96.;
const SECTION_GAP: f32 = 14.;
const LABEL_GAP: f32 = 6.;
const TILE: f32 = 28.;
const BADGE: f32 = 18.;
const MENU_W: f32 = INSPECTOR_W - 2. * PAD;
const MENU_MAX_H: f32 = 280.;
/// The Based on menu's width at the end of its row.
const ROW_MENU_W: f32 = 168.;
/// A click on a trigger right after its menu or the picker closed (the
/// same click) doesn't reopen it.
const REOPEN: Duration = Duration::from_millis(250);
/// The tools and Report to you sheets (flock-flow-tools.png: each panel
/// is 1000 × 1420 px at 2×), floating this far in from the canvas's edges.
pub(super) const SHEET_W: f32 = 500.;
const SHEET_MARGIN: f32 = 16.;
const SHEET_RADIUS: f32 = 12.;
/// A sheet's padding (the PNG's 40px at 2×).
pub(super) const SHEET_PAD: f32 = 20.;

/// The four role selectors the model picker offers before the models.
const ROLES: [&str; 4] = ["@lead", "@worker", "@runner", "@reviewer"];
/// The tool chips in the design's order.
const CHIPS: [(Builtin, &str); 6] = [
    (Builtin::Terminal, "Terminal"),
    (Builtin::Debugger, "Debugger"),
    (Builtin::Browser, "Browser"),
    (Builtin::Web, "Web"),
    (Builtin::Computer, "Computer"),
    (Builtin::EditFiles, "Edit files"),
];
const EFFORTS: [(Effort, &str); 4] = [(Effort::Low, "low"), (Effort::Medium, "medium"), (Effort::High, "high"), (Effort::XHigh, "xhigh")];
const CONDITIONS: [&str; 4] = ["Passed", "Contains text", "Field equals", "Judge"];
const PR_FILTERS: [&str; 3] = ["Comments that mention @flock", "Every review comment", "PRs with a label"];

#[derive(Clone, Debug)]
pub enum InspectorEvent {
    /// "Add MCP server": Settings › MCP.
    OpenMcpSettings,
    /// A refusal or a hint to show briefly.
    Notice(SharedString),
}

/// A text field of the inspector. One input per slot, reused for every
/// node that has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Role,
    Purpose,
    Instructions,
    Copies,
    Budget,
    Title,
    Command,
    Timeout,
    TestFilter,
    CondText,
    CondPath,
    CondEquals,
    CondQuestion,
    Question,
    CommitTemplate,
    PrLabel,
    Pattern,
    Debounce,
    ScheduleValue,
    SwarmName,
    SwarmOutputs,
    FlowName,
    FlowBudget,
    MaxAgents,
    MaxDepth,
}

impl Slot {
    const LINES: [Slot; 20] = [
        Slot::Role,
        Slot::Copies,
        Slot::Budget,
        Slot::Title,
        Slot::Command,
        Slot::Timeout,
        Slot::TestFilter,
        Slot::CondText,
        Slot::CondPath,
        Slot::CondEquals,
        Slot::PrLabel,
        Slot::Pattern,
        Slot::Debounce,
        Slot::ScheduleValue,
        Slot::SwarmName,
        Slot::SwarmOutputs,
        Slot::FlowName,
        Slot::FlowBudget,
        Slot::MaxAgents,
        Slot::MaxDepth,
    ];
    const AREAS: [Slot; 5] = [Slot::Purpose, Slot::Instructions, Slot::CondQuestion, Slot::Question, Slot::CommitTemplate];

    /// The typing key: keystrokes into one slot within a moment are one undo step.
    fn key(self) -> &'static str {
        match self {
            Slot::Role => "role",
            Slot::Purpose => "purpose",
            Slot::Instructions => "instructions",
            Slot::Copies => "copies",
            Slot::Budget => "budget",
            Slot::Title => "title",
            Slot::Command => "command",
            Slot::Timeout => "timeout",
            Slot::TestFilter => "filter",
            Slot::CondText => "condition-text",
            Slot::CondPath => "condition-path",
            Slot::CondEquals => "condition-equals",
            Slot::CondQuestion => "condition-question",
            Slot::Question => "question",
            Slot::CommitTemplate => "commit-template",
            Slot::PrLabel => "pr-label",
            Slot::Pattern => "pattern",
            Slot::Debounce => "debounce",
            Slot::ScheduleValue => "schedule",
            Slot::SwarmName => "swarm-name",
            Slot::SwarmOutputs => "outputs",
            Slot::FlowName => "name",
            Slot::FlowBudget => "flow-budget",
            Slot::MaxAgents => "max-agents",
            Slot::MaxDepth => "max-depth",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Slot::Role => "Role name",
            Slot::Purpose => "What a parent reads to decide when to hand it work",
            Slot::Instructions => "Its own part of the system prompt",
            Slot::Copies => "1",
            Slot::Budget | Slot::FlowBudget | Slot::Timeout => "none",
            Slot::Title => "Title",
            Slot::Command => "cargo test",
            Slot::TestFilter => "every test",
            Slot::CondText => "text to look for",
            Slot::CondPath => "verdict",
            Slot::CondEquals => "pass",
            Slot::CondQuestion => "Did it find what it was asked for?",
            Slot::Question => "What to ask before going on",
            Slot::CommitTemplate => "{summary}",
            Slot::PrLabel => "label",
            Slot::Pattern => "src/**/*.rs",
            Slot::Debounce => "1000",
            Slot::ScheduleValue => "",
            Slot::SwarmName => "Swarm name",
            Slot::SwarmOutputs => "findings",
            Slot::FlowName => "Flow name",
            Slot::MaxAgents => "32",
            Slot::MaxDepth => "2",
        }
    }

    fn is_flow(self) -> bool {
        matches!(self, Slot::FlowName | Slot::FlowBudget | Slot::MaxAgents | Slot::MaxDepth)
    }
}

// What a slot says and how text goes back. Pure, so a field can tell
// whether its text still means what the doc holds (then it is left alone
// while focused) by putting it into a copy and comparing.

/// `$5.00`; blank for none.
fn money(value: Option<f64>) -> String {
    value.map_or_else(String::new, |value| format!("${value:.2}"))
}

/// `Some(None)` for blank, `Some(Some(v))` for an amount, `None` when it
/// isn't one (the doc keeps what it had).
fn parse_money(text: &str) -> Option<Option<f64>> {
    let text = text.trim();
    let text = text.strip_prefix('$').unwrap_or(text).trim();
    if text.is_empty() {
        return Some(None);
    }
    text.parse::<f64>().ok().filter(|value| value.is_finite() && *value >= 0.).map(Some)
}

/// A blank or a number.
fn parse_optional(text: &str) -> Option<Option<u32>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(None);
    }
    text.parse().ok().map(Some)
}

/// A JSON value as a field shows it: strings bare.
pub(super) fn json_text(value: &Json) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

/// A field's text as a JSON value: `string`-typed (or unparsable) text is
/// a string, else what it parses as (`3`, `true`, `[1]`).
pub(super) fn json_value(text: &str, ty: Option<&str>) -> Json {
    if ty == Some("string") {
        return Json::String(text.to_owned());
    }
    serde_json::from_str::<Json>(text.trim())
        .ok()
        .filter(|value| !value.is_string())
        .unwrap_or_else(|| Json::String(text.to_owned()))
}

fn condition_text(slot: Slot, condition: &Condition) -> Option<String> {
    match (slot, condition) {
        (Slot::CondText, Condition::Contains { text }) => Some(text.clone()),
        (Slot::CondPath, Condition::Field { path, .. }) => Some(path.clone()),
        (Slot::CondEquals, Condition::Field { equals, .. }) => Some(json_text(equals)),
        (Slot::CondQuestion, Condition::Judge { question }) => Some(question.clone()),
        _ => None,
    }
}

fn put_condition(slot: Slot, text: &str, condition: &mut Condition) {
    match (slot, condition) {
        (Slot::CondText, Condition::Contains { text: value }) => *value = text.to_owned(),
        (Slot::CondPath, Condition::Field { path, .. }) => *path = text.to_owned(),
        (Slot::CondEquals, Condition::Field { equals, .. }) => *equals = json_value(text, None),
        (Slot::CondQuestion, Condition::Judge { question }) => *question = text.to_owned(),
        _ => {}
    }
}

fn node_text(slot: Slot, kind: &NodeKind) -> Option<String> {
    Some(match (slot, kind) {
        (Slot::Role, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.role.clone(),
        (Slot::Purpose, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.purpose.clone(),
        (Slot::Instructions, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.instructions.clone(),
        (Slot::Copies, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.limits.copies.to_string(),
        (Slot::Budget, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => money(agent.limits.budget_per_task),
        (
            Slot::Title,
            NodeKind::RunCommand { title, .. } | NodeKind::RunTests { title, .. } | NodeKind::Build { title, .. } | NodeKind::McpTool { title, .. },
        ) => title.clone(),
        (Slot::Command, NodeKind::RunCommand { command, .. }) => command.clone(),
        (Slot::Timeout, NodeKind::RunCommand { timeout_secs, .. }) => timeout_secs.map_or_else(String::new, |secs| secs.to_string()),
        (Slot::TestFilter, NodeKind::RunTests { filter, .. }) => filter.clone().unwrap_or_default(),
        (
            Slot::CondText | Slot::CondPath | Slot::CondEquals | Slot::CondQuestion,
            NodeKind::Branch { condition } | NodeKind::LoopUntil { condition, .. },
        ) => return condition_text(slot, condition),
        (Slot::Question, NodeKind::AskMeFirst { question }) => question.clone(),
        (Slot::CommitTemplate, NodeKind::Commit { message: CommitMessage::Template { text }, .. }) => text.clone(),
        (Slot::PrLabel, NodeKind::OnPrComment { filter: PrCommentFilter::Label { label } }) => label.clone(),
        (Slot::Pattern, NodeKind::OnFileSave { pattern, .. }) => pattern.clone(),
        (Slot::Debounce, NodeKind::OnFileSave { debounce_ms, .. }) => debounce_ms.to_string(),
        (Slot::ScheduleValue, NodeKind::OnSchedule { schedule }) => match schedule {
            Schedule::EveryMinutes { minutes } => minutes.to_string(),
            Schedule::Daily { at } | Schedule::Weekdays { at } => at.clone(),
        },
        (Slot::SwarmOutputs, NodeKind::SwarmOutput { outputs }) => outputs.join(", "),
        _ => return None,
    })
}

fn put_node(slot: Slot, text: &str, kind: &mut NodeKind) {
    match (slot, kind) {
        (Slot::Role, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.role = text.to_owned(),
        (Slot::Purpose, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.purpose = text.to_owned(),
        (Slot::Instructions, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => agent.instructions = text.to_owned(),
        (Slot::Copies, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => {
            if let Ok(copies) = text.trim().parse::<u32>() {
                agent.limits.copies = copies.clamp(1, 64) as u16;
            }
        }
        (Slot::Budget, NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) => {
            if let Some(budget) = parse_money(text) {
                agent.limits.budget_per_task = budget;
            }
        }
        (
            Slot::Title,
            NodeKind::RunCommand { title, .. } | NodeKind::RunTests { title, .. } | NodeKind::Build { title, .. } | NodeKind::McpTool { title, .. },
        ) => *title = text.to_owned(),
        (Slot::Command, NodeKind::RunCommand { command, .. }) => *command = text.to_owned(),
        (Slot::Timeout, NodeKind::RunCommand { timeout_secs, .. }) => {
            if let Some(secs) = parse_optional(text) {
                *timeout_secs = secs.filter(|secs| *secs > 0);
            }
        }
        (Slot::TestFilter, NodeKind::RunTests { filter, .. }) => *filter = (!text.trim().is_empty()).then(|| text.to_owned()),
        (
            Slot::CondText | Slot::CondPath | Slot::CondEquals | Slot::CondQuestion,
            NodeKind::Branch { condition } | NodeKind::LoopUntil { condition, .. },
        ) => put_condition(slot, text, condition),
        (Slot::Question, NodeKind::AskMeFirst { question }) => *question = text.to_owned(),
        (Slot::CommitTemplate, NodeKind::Commit { message: CommitMessage::Template { text: template }, .. }) => *template = text.to_owned(),
        (Slot::PrLabel, NodeKind::OnPrComment { filter: PrCommentFilter::Label { label } }) => *label = text.to_owned(),
        (Slot::Pattern, NodeKind::OnFileSave { pattern, .. }) => *pattern = text.to_owned(),
        (Slot::Debounce, NodeKind::OnFileSave { debounce_ms, .. }) => {
            if let Ok(ms) = text.trim().parse() {
                *debounce_ms = ms;
            }
        }
        (Slot::ScheduleValue, NodeKind::OnSchedule { schedule }) => match schedule {
            Schedule::EveryMinutes { minutes } => {
                if let Ok(value) = text.trim().parse::<u32>() {
                    *minutes = value.max(1);
                }
            }
            Schedule::Daily { at } | Schedule::Weekdays { at } => *at = text.trim().to_owned(),
        },
        (Slot::SwarmOutputs, NodeKind::SwarmOutput { outputs }) => {
            *outputs = text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect();
        }
        _ => {}
    }
}

fn meta_text(slot: Slot, meta: &FlowMeta) -> Option<String> {
    Some(match slot {
        Slot::FlowName => meta.name.clone(),
        Slot::FlowBudget => money(meta.limits.budget),
        Slot::MaxAgents => meta.limits.max_agents.to_string(),
        Slot::MaxDepth => meta.limits.max_depth.to_string(),
        _ => return None,
    })
}

fn put_meta(slot: Slot, text: &str, meta: &mut FlowMeta) {
    match slot {
        Slot::FlowName => meta.name = text.to_owned(),
        Slot::FlowBudget => {
            if let Some(budget) = parse_money(text) {
                meta.limits.budget = budget;
            }
        }
        Slot::MaxAgents => {
            if let Ok(agents) = text.trim().parse::<u32>() {
                meta.limits.max_agents = agents.clamp(1, 256) as u16;
            }
        }
        Slot::MaxDepth => {
            if let Ok(depth) = text.trim().parse::<u32>() {
                meta.limits.max_depth = depth.min(8) as u8;
            }
        }
        _ => {}
    }
}

/// What the fields read from the doc.
struct Snapshot {
    node: Option<(NodeId, NodeKind)>,
    meta: FlowMeta,
    /// A selected Swarm node's swarm and its name.
    swarm: Option<(SwarmId, String)>,
}

impl Snapshot {
    fn text(&self, slot: Slot) -> Option<String> {
        if slot.is_flow() {
            return meta_text(slot, &self.meta);
        }
        if slot == Slot::SwarmName {
            return self.swarm.as_ref().map(|(_, name)| name.clone());
        }
        node_text(slot, &self.node.as_ref()?.1)
    }

    /// Whether `text` in `slot` means what the doc holds.
    fn agrees(&self, slot: Slot, text: &str) -> bool {
        if slot.is_flow() {
            let mut meta = self.meta.clone();
            put_meta(slot, text, &mut meta);
            return meta == self.meta;
        }
        if slot == Slot::SwarmName {
            return self.swarm.as_ref().is_some_and(|(_, name)| name == text);
        }
        let Some((_, kind)) = &self.node else { return true };
        let mut changed = kind.clone();
        put_node(slot, text, &mut changed);
        changed == *kind
    }
}

/// A selector without its `:effort` suffix.
pub(super) fn strip_effort(selector: &str) -> &str {
    match selector.rsplit_once(':') {
        Some((head, tail)) if geometry::effort_from(tail).is_some() || tail == "off" || tail == "minimal" => head,
        _ => selector,
    }
}

/// `picked` replacing the model of `old`, keeping its effort suffix.
fn with_suffix(old: &str, picked: &str) -> String {
    let old = old.trim();
    match old.len() - strip_effort(old).len() {
        0 => picked.to_owned(),
        suffix => format!("{picked}{}", &old[old.len() - suffix..]),
    }
}

/// A provider id as people write it.
fn provider_title(provider: &str) -> String {
    match provider {
        "openai" | "openai-codex" | "openai-codex-device" => "OpenAI".to_owned(),
        "anthropic-api" => "Anthropic API".to_owned(),
        "openrouter" => "OpenRouter".to_owned(),
        "deepseek" => "DeepSeek".to_owned(),
        "xai" | "x-ai" => "xAI".to_owned(),
        "lm-studio" => "LM Studio".to_owned(),
        provider if provider.starts_with("google") => "Google".to_owned(),
        provider => geometry::title_case(provider),
    }
}

/// Which wires a Connections row lists.
#[derive(Clone, Copy)]
enum Link {
    /// The other end of `kind` wires coming in.
    From(WireKind),
    /// The other end of `kind` wires going out.
    To(WireKind),
    Talk,
}

/// The nodes `id` is linked to one way, by name, each once.
fn linked(doc: &FlowDoc, id: &NodeId, link: Link) -> Vec<(NodeId, String)> {
    let graph = doc.graph();
    let mut out: Vec<(NodeId, String)> = Vec::new();
    for wire in &graph.wires {
        let other = match link {
            Link::From(kind) => (wire.kind == kind && &wire.to.node == id).then_some(&wire.from.node),
            Link::To(kind) => (wire.kind == kind && &wire.from.node == id).then_some(&wire.to.node),
            Link::Talk if wire.kind == WireKind::CanTalk && &wire.from.node == id => Some(&wire.to.node),
            Link::Talk if wire.kind == WireKind::CanTalk && &wire.to.node == id => Some(&wire.from.node),
            Link::Talk => None,
        };
        let Some(other) = other else { continue };
        if out.iter().any(|(known, _)| known == other) {
            continue;
        }
        if let Some(node) = graph.node(other) {
            out.push((other.clone(), edit::node_name(doc.flow(), node)));
        }
    }
    out
}

/// "the Orchestrator reads this": the one agent handing it work, else its parents.
fn purpose_hint(doc: &FlowDoc, id: &NodeId) -> String {
    let graph = doc.graph();
    let givers: Vec<String> = linked(doc, id, Link::From(WireKind::HandsWorkTo))
        .into_iter()
        .filter(|(giver, _)| graph.node(giver).is_some_and(|node| matches!(node.kind, NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. })))
        .map(|(_, name)| name)
        .collect();
    match givers.as_slice() {
        [one] => format!("the {one} reads this"),
        _ => "parents read this".to_owned(),
    }
}

fn subtitle(doc: &FlowDoc, kind: &NodeKind, title: &str) -> String {
    let copies = |word: &str, agent: &AgentNode| match agent.limits.copies {
        0 | 1 => word.to_owned(),
        copies => format!("{word} · up to {copies} copies"),
    };
    match kind {
        NodeKind::Agent(agent) => copies("Agent", agent),
        NodeKind::TeamLead(agent) => copies("Team lead", agent),
        NodeKind::Swarm { swarm } => match doc.flow().swarms.get(swarm) {
            Some(swarm) => {
                let inner = swarm.graph.nodes.iter().filter(|node| !matches!(node.kind, NodeKind::SwarmInput | NodeKind::SwarmOutput { .. })).count();
                format!("Swarm · {inner} node{}", if inner == 1 { "" } else { "s" })
            }
            None => "Swarm".to_owned(),
        },
        NodeKind::ReportToYou(_) => "Where the flow's result goes".to_owned(),
        kind if edit::kind_name(kind) != title => edit::kind_name(kind).to_owned(),
        kind => match geometry::group(kind) {
            Group::Agent => "Agent",
            Group::Control => "Flow control",
            Group::Tool => "Tool",
            Group::Trigger if matches!(kind, NodeKind::SwarmInput | NodeKind::SwarmOutput { .. }) => "Inside a swarm",
            Group::Trigger => "Trigger",
            Group::Output => "Output",
        }
        .to_owned(),
    }
}

fn wire_word(kind: WireKind) -> &'static str {
    match kind {
        WireKind::RunsNext => "Runs next",
        WireKind::HandsWorkTo => "Hands work to",
        WireKind::Results => "Results",
        WireKind::CanTalk => "Can talk",
    }
}

fn wire_color(kind: WireKind, t: &Tokens) -> Hsla {
    match kind {
        WireKind::RunsNext => t.flow.exec,
        WireKind::HandsWorkTo => t.flow.delegate,
        WireKind::Results => t.flow.data,
        WireKind::CanTalk => t.flow.talk,
    }
}

fn condition_index(condition: &Condition) -> usize {
    match condition {
        Condition::Passed => 0,
        Condition::Contains { .. } => 1,
        Condition::Field { .. } => 2,
        Condition::Judge { .. } => 3,
    }
}

/// Set a Parallel's lanes or a Wait for all's inputs to `count` as one
/// edit. Wires on the ports that go are taken out, except that the first
/// of them moves to the last port left when nothing is wired there.
fn port_count_edit(flow: &Flow, scope: &[NodeId], id: &NodeId, count: u8) -> Option<Edit> {
    let graph = edit::graph(flow, scope)?;
    let node = graph.node(id)?;
    let mut after = node.kind.clone();
    let (old, outputs) = match &mut after {
        NodeKind::Parallel { lanes } => (std::mem::replace(lanes, count), true),
        NodeKind::WaitForAll { inputs } => (std::mem::replace(inputs, count), false),
        _ => return None,
    };
    if old == count {
        return None;
    }
    let set = Edit::SetNode { scope: scope.to_vec(), node: id.clone(), before: node.kind.clone(), after };
    if count > old || count == 0 {
        return Some(set);
    }
    fn end(wire: &Wire, outputs: bool) -> &dove_flow::model::PortRef {
        if outputs { &wire.from } else { &wire.to }
    }
    let gone: Vec<PortId> = (count..old).map(|ix| PortId::new(ports::lane(ix))).collect();
    let last = PortId::new(ports::lane(count - 1));
    let mut free = !graph.wires.iter().any(|wire| end(wire, outputs).node == *id && end(wire, outputs).port == last);
    let mut edits = Vec::new();
    let mut taken = Vec::new();
    for (ix, wire) in graph.wires.iter().enumerate() {
        if end(wire, outputs).node != *id || !gone.contains(&end(wire, outputs).port) {
            continue;
        }
        if free {
            free = false;
            let mut moved = wire.clone();
            if outputs {
                moved.from.port = last.clone();
            } else {
                moved.to.port = last.clone();
            }
            edits.push(Edit::SetWire { scope: scope.to_vec(), before: wire.clone(), after: moved });
        } else {
            taken.push((ix, wire.clone()));
        }
    }
    if !taken.is_empty() {
        edits.push(Edit::Remove { scope: scope.to_vec(), nodes: Vec::new(), wires: taken });
    }
    if edits.is_empty() {
        return Some(set);
    }
    edits.push(set);
    Some(Edit::Batch(edits))
}

/// Change a Parallel's or Wait for all's port count through [`port_count_edit`].
fn set_port_count(this: &mut Inspector, id: &NodeId, count: u8, cx: &mut Context<Inspector>) {
    this.doc.update(cx, |doc, cx| {
        let scope = doc.scope().to_vec();
        if let Some(edit) = port_count_edit(doc.flow(), &scope, id, count) {
            doc.apply(edit, cx);
        }
    });
}

fn new_condition(index: usize) -> Condition {
    match index {
        1 => Condition::Contains { text: String::new() },
        2 => Condition::Field { path: String::new(), equals: Json::String(String::new()) },
        3 => Condition::Judge { question: String::new() },
        _ => Condition::Passed,
    }
}

/// The properties of a tool's input schema, in order, with their types.
pub(super) fn schema_props(tool: Option<&McpToolInfo>) -> Vec<(String, Option<String>)> {
    tool.and_then(|tool| tool.schema.as_ref())
        .and_then(|schema| schema.get("properties"))
        .and_then(Json::as_object)
        .map(|props| {
            props
                .iter()
                .map(|(key, prop)| (key.clone(), prop.get("type").and_then(Json::as_str).map(str::to_owned)))
                .collect()
        })
        .unwrap_or_default()
}

/// An MCP tool node's argument rows: its schema's properties, then the
/// arguments it has that the schema doesn't name.
fn arg_keys(tool: Option<&McpToolInfo>, args: &Map<String, Json>) -> Vec<String> {
    let mut keys: Vec<String> = schema_props(tool).into_iter().map(|(key, _)| key).collect();
    keys.extend(args.keys().filter(|key| !keys.contains(key)).cloned().collect::<Vec<_>>());
    keys
}

/// Set (or, blank, remove) argument `key` from a field's text.
pub(super) fn put_arg(args: &mut Map<String, Json>, key: &str, text: &str, ty: Option<&str>) {
    if text.is_empty() {
        args.remove(key);
    } else {
        args.insert(key.to_owned(), json_value(text, ty));
    }
}

// Shared pieces (the sheets use them too).

/// Hints at the right of a label ("optional"), as faint as the design's.
pub(super) fn faint(t: &Tokens) -> Hsla {
    t.text_muted.opacity(0.65)
}

/// Clay text on a clay tint: the accent lifted toward the ink.
pub(super) fn accent_ink(t: &Tokens) -> Hsla {
    t.accent.blend(t.text.opacity(0.3))
}

fn knob(t: &Tokens) -> Hsla {
    if t.dark { t.text } else { t.on_primary }
}

pub(super) fn label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(px(SMALL)).text_color(t.text_secondary).child(text.into())
}

pub(super) fn note(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().w_full().text_size(px(SMALL)).line_height(px(18.)).text_color(t.text_muted).child(text.into())
}

/// A label (and its hint at the right) over a field.
pub(super) fn section(name: impl Into<SharedString>, hint: Option<SharedString>, body: impl IntoElement, t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .gap(px(LABEL_GAP))
        .child(
            h_flex()
                .w_full()
                .gap(px(8.))
                .justify_between()
                .child(label(name, t).flex_none())
                .children(hint.map(|hint| div().min_w_0().truncate().text_size(px(SMALL)).text_color(faint(t)).child(hint))),
        )
        .child(body)
}

/// A label at the left and its control at the right (Limits).
pub(super) fn row(name: impl Into<SharedString>, control: impl IntoElement, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .min_h(px(ROW_FIELD_H))
        .gap(px(12.))
        .justify_between()
        .child(div().min_w_0().text_size(px(TEXT)).text_color(t.text).child(name.into()))
        .child(control)
}

/// An input's frame: the design's #272421 fill, clay while focused.
pub(super) fn field_box(height: f32, focused: bool, t: &Tokens) -> Div {
    h_flex()
        .h(px(height))
        .px(px(10.))
        .gap(px(8.))
        .rounded(px(8.))
        .bg(t.flow.node_bg)
        .border_1()
        .border_color(if focused { t.accent_border } else { t.border_strong })
}

/// The design's toggle (36 × 20, the knob at the end it is on).
pub(super) fn switch(on: bool, t: &Tokens) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(36.))
        .h(px(20.))
        .rounded(px(10.))
        .bg(if on { t.accent } else { t.border_strong })
        .child(div().absolute().top(px(2.)).left(px(if on { 18. } else { 2. })).size(px(16.)).rounded_full().bg(knob(t)))
}

/// A Lucide glyph on a tinted 30px tile (the report's cards).
pub(super) fn tile(icon: IconName, size: f32, bg: Hsla, fg: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(size * 0.26))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(icon).size(px(size * 0.53)).text_color(fg))
}

/// A track of equal segments, the chosen one raised. `pick` gets the
/// segment clicked.
pub(super) fn segmented(
    id: &'static str,
    options: &[&'static str],
    selected: Option<usize>,
    height: f32,
    pick: impl Fn(&mut Inspector, usize, &mut Context<Inspector>) + 'static,
    t: &Tokens,
    cx: &Context<Inspector>,
) -> Div {
    segmented_on(t.flow.node_bg, id, options, selected, height, pick, t, cx)
}

/// [`segmented`] on a `track` colour (on a card, a step lighter than it).
#[allow(clippy::too_many_arguments)]
pub(super) fn segmented_on(
    track: Hsla,
    id: &'static str,
    options: &[&'static str],
    selected: Option<usize>,
    height: f32,
    pick: impl Fn(&mut Inspector, usize, &mut Context<Inspector>) + 'static,
    t: &Tokens,
    cx: &Context<Inspector>,
) -> Div {
    let pick = Rc::new(pick);
    let hover_text = t.text_secondary;
    h_flex()
        .w_full()
        .h(px(height))
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(track)
        .children(options.iter().enumerate().map(|(ix, option)| {
            let active = selected == Some(ix);
            let pick = pick.clone();
            div()
                .id((id, ix))
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(px(TEXT))
                .whitespace_nowrap()
                .map(|segment| {
                    if active {
                        segment.bg(t.border_strong).text_color(t.text).font_weight(FontWeight::MEDIUM)
                    } else {
                        segment
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(move |style| style.text_color(hover_text))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| pick(this, ix, cx)))
                    }
                })
                .child(*option)
        }))
}

/// − value + within `min..=max`.
fn stepper(
    id: &'static str,
    value: u8,
    min: u8,
    max: u8,
    set: impl Fn(&mut Inspector, u8, &mut Context<Inspector>) + 'static,
    t: &Tokens,
    cx: &Context<Inspector>,
) -> Div {
    let set = Rc::new(set);
    let hover = t.hover_bg;
    let step = |ix: usize, icon: IconName, to: Option<u8>| {
        let set = set.clone();
        div()
            .id((id, ix))
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .child(Icon::new(icon).size(px(13.)).text_color(if to.is_some() { t.text_secondary } else { faint(t) }))
            .when_some(to, |button, to| {
                button
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| set(this, to, cx)))
            })
    };
    h_flex()
        .flex_none()
        .h(px(ROW_FIELD_H))
        .p(px(1.))
        .rounded(px(8.))
        .bg(t.flow.node_bg)
        .border_1()
        .border_color(t.border_strong)
        .child(step(0, IconName::Minus, (value > min).then(|| value - 1)))
        .child(
            div()
                .w(px(32.))
                .text_center()
                .font_family(t.mono_font.clone())
                .text_size(px(TEXT))
                .text_color(t.text)
                .child(value.to_string()),
        )
        .child(step(1, IconName::Plus, (value < max).then(|| value + 1)))
}

/// A sheet's title and line under it, with the back arrow that closes it.
pub(super) fn sheet_header(
    this: &Inspector,
    back_target: &'static str,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    t: &Tokens,
    cx: &Context<Inspector>,
) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .gap(px(8.))
        .child(
            icon_button("flow-sheet-back", IconName::ArrowLeft, t)
                .mt(px(-2.))
                .ml(px(-4.))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.tools = None;
                    this.report_open = false;
                    this.adding_destination = false;
                    cx.notify();
                }))
                .child(this.probe(back_target)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(title.into()),
                )
                .child(div().truncate().text_size(px(SMALL)).text_color(t.text_muted).child(subtitle.into())),
        )
}

/// "+ Add MCP server · opens Settings › MCP servers": a dashed row.
pub(super) fn dashed_row(id: &'static str, text: &'static str, hint: &'static str, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .w_full()
        .h(px(34.))
        .pl(px(17.))
        .pr(px(14.))
        .gap(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_dashed()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(Icon::new(IconName::Plus).size(px(13.)).text_color(accent_ink(t)))
        .child(div().flex_none().text_size(px(14.)).text_color(accent_ink(t)).child(text))
        .child(div().flex_1().min_w_0().truncate().text_right().text_size(px(SMALL)).text_color(faint(t)).child(hint))
}

fn icon_button(id: &'static str, icon: IconName, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    div()
        .id(id)
        .flex_none()
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(Icon::new(icon).size(px(16.)).text_color(t.text_muted))
}

/// The red (or amber) lines a node's problems make under its header.
fn problem_lines(problems: &[&Problem], t: &Tokens) -> Div {
    v_flex().w_full().gap(px(4.)).children(problems.iter().map(|problem| {
        let (icon, color) = match problem.severity {
            Severity::Error => (IconName::CircleAlert, t.danger),
            Severity::Warning => (IconName::TriangleAlert, t.warning),
        };
        h_flex()
            .w_full()
            .items_start()
            .gap(px(6.))
            .child(div().flex_none().pt(px(2.)).child(Icon::new(icon).size(px(13.)).text_color(color)))
            .child(div().flex_1().min_w_0().text_size(px(SMALL)).line_height(px(17.)).text_color(color).child(problem.message.clone()))
    }))
}

type Act = Rc<dyn Fn(&mut Inspector, &mut Window, &mut Context<Inspector>)>;

/// One row of a dropdown; `act: None` is shown but can't be picked.
pub(super) struct MenuItem {
    label: SharedString,
    selected: bool,
    mono: bool,
    act: Option<Act>,
}

impl MenuItem {
    pub(super) fn new(
        label: impl Into<SharedString>,
        selected: bool,
        act: impl Fn(&mut Inspector, &mut Window, &mut Context<Inspector>) + 'static,
    ) -> Self {
        MenuItem { label: label.into(), selected, mono: false, act: Some(Rc::new(act)) }
    }

    pub(super) fn disabled(label: impl Into<SharedString>) -> Self {
        MenuItem { label: label.into(), selected: false, mono: false, act: None }
    }

    pub(super) fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    Effort,
    BasedOn,
    Condition,
    McpServer,
    McpTool,
    PrFilter,
    /// A destination's own condition.
    DestWhen(usize),
    /// A destination's channel, when its tool's schema lists the choices.
    Channel(usize),
    /// The agent node's guards' Add guard menu.
    Guards,
    /// The flow's guards' Add guard menu.
    FlowGuards,
}

impl Menu {
    /// Unique per menu, for element ids.
    fn key(self) -> usize {
        match self {
            Menu::Effort => 0,
            Menu::BasedOn => 1,
            Menu::Condition => 2,
            Menu::McpServer => 3,
            Menu::McpTool => 4,
            Menu::PrFilter => 5,
            Menu::Guards => 6,
            Menu::FlowGuards => 7,
            Menu::DestWhen(ix) => 16 + ix * 2,
            Menu::Channel(ix) => 17 + ix * 2,
        }
    }
}

/// Typing keys for the per-row fields: one per row, so typing into two
/// destinations' (or two arguments') fields is two undo steps. Past the
/// last, rows share the last key.
const DEST_KEYS: [&str; 16] = [
    "destination-0", "destination-1", "destination-2", "destination-3", "destination-4", "destination-5", "destination-6",
    "destination-7", "destination-8", "destination-9", "destination-10", "destination-11", "destination-12", "destination-13",
    "destination-14", "destination-15",
];
const ARG_KEYS: [&str; 16] = [
    "mcp-arg-0", "mcp-arg-1", "mcp-arg-2", "mcp-arg-3", "mcp-arg-4", "mcp-arg-5", "mcp-arg-6", "mcp-arg-7", "mcp-arg-8", "mcp-arg-9",
    "mcp-arg-10", "mcp-arg-11", "mcp-arg-12", "mcp-arg-13", "mcp-arg-14", "mcp-arg-15",
];

fn row_key(keys: &[&'static str; 16], ix: usize) -> &'static str {
    keys[ix.min(keys.len() - 1)]
}

/// The MCP servers and tools of the project, loaded once when first needed.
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

/// Inputs made per row: a destination's channel, an MCP tool's argument.
#[derive(Clone, Copy)]
enum List {
    Destination,
    Arg,
}

fn load_models() -> Result<Vec<ModelInfo>, SharedString> {
    let load = || -> anyhow::Result<Vec<ModelInfo>> {
        let catalog = native::catalog()?;
        let auth = native::auth()?;
        Ok(catalog
            .available(&*auth)
            .into_iter()
            .map(|model| ModelInfo {
                id: format!("{}/{}", model.provider, model.id).into(),
                name: model.name.clone(),
                provider: Some(model.provider.clone()),
            })
            .collect())
    };
    load().map_err(|err| format!("Models can't be read: {err:#}").into())
}

/// The agent definitions an agent can be based on: the project's, the
/// user's, then the bundled ones.
fn load_definitions(cwd: Option<PathBuf>) -> Vec<String> {
    let found = native::agent_dir()
        .zip(cwd.or_else(|| std::env::current_dir().ok()))
        .map(|(agent_dir, cwd)| dove_agent::discover_agents(&cwd, &agent_dir).into_iter().map(|def| def.name).collect::<Vec<_>>());
    match found {
        Some(names) if !names.is_empty() => names,
        _ => dove_flow::default::bundled().into_iter().map(|def| def.name).collect(),
    }
}

pub struct Inspector {
    doc: Entity<FlowDoc>,
    /// The project the editor was opened from (for its MCP servers).
    cwd: Option<PathBuf>,
    focus: FocusHandle,
    lines: Vec<(Slot, Entity<InputState>)>,
    areas: Vec<(Slot, Entity<TextareaState>)>,
    /// The scope and selection the fields were last filled for.
    shown: (Vec<NodeId>, Selection),
    models: Option<Result<Vec<ModelInfo>, SharedString>>,
    definitions: Vec<String>,
    pub(super) mcp: Mcp,
    mcp_task: Option<Task<()>>,
    /// The Model field's window bounds, for the picker to rise from.
    model_field: Rc<Cell<Bounds<Pixels>>>,
    picker: Option<(Entity<ModelPicker>, Subscription)>,
    picker_closed: Option<Instant>,
    pub(super) menu: Option<Menu>,
    menu_closed: Option<(Menu, Instant)>,
    pub(super) tools: Option<ToolsSheet>,
    pub(super) tool_search: Entity<InputState>,
    /// The Report to you sheet is open (over the canvas) for the selected Report node.
    pub(super) report_open: bool,
    /// The Report sheet's "Add a destination" list is open.
    pub(super) adding_destination: bool,
    pub(super) dest_inputs: Vec<Entity<InputState>>,
    /// The argument each destination's field edits (`channel`).
    pub(super) dest_keys: Vec<String>,
    arg_inputs: Vec<Entity<InputState>>,
    arg_keys: Vec<String>,
    new_arg: Entity<InputState>,
    _tasks: Vec<Task<()>>,
    list_subscriptions: Vec<Subscription>,
    /// Where the automation targets were painted (window px), from the last frame.
    targets: Rc<RefCell<Vec<(SharedString, Bounds<Pixels>)>>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InspectorEvent> for Inspector {}

impl Inspector {
    pub fn new(doc: Entity<FlowDoc>, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions =
            vec![cx.subscribe_in(&doc, window, |this, _, event: &DocEvent, window, cx| this.doc_event(event, window, cx))];
        // The Guards sections list the user's guards for the project.
        let guards = GuardLibrary::global(cx);
        guards.update(cx, |library, cx| library.reload(cwd.clone(), cx));
        subscriptions.push(cx.observe(&guards, |_, _, cx| cx.notify()));
        let mut lines = Vec::with_capacity(Slot::LINES.len());
        for slot in Slot::LINES {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(slot.placeholder()));
            subscriptions.push(cx.subscribe_in(&state, window, move |this, state, event: &InputEvent, window, cx| {
                let text = state.read(cx).value().to_string();
                this.slot_event(slot, text, event, window, cx);
            }));
            lines.push((slot, state));
        }
        let mut areas = Vec::with_capacity(Slot::AREAS.len());
        for slot in Slot::AREAS {
            let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6).placeholder(slot.placeholder()));
            subscriptions.push(cx.subscribe_in(&state, window, move |this, state, event: &InputEvent, window, cx| {
                let text = state.read(cx).value().to_string();
                this.slot_event(slot, text, event, window, cx);
            }));
            areas.push((slot, state));
        }
        let tool_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search tools"));
        subscriptions.push(cx.subscribe(&tool_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));
        let new_arg = cx.new(|cx| InputState::new(window, cx).placeholder("add an argument, then Enter"));
        subscriptions.push(cx.subscribe_in(&new_arg, window, |this, state, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let key = state.read(cx).value().trim().to_owned();
                this.add_arg(key, window, cx);
            }
        }));

        let models = cx.background_executor().spawn(async { load_models() });
        let definitions = cx.background_executor().spawn({
            let cwd = cwd.clone();
            async move { load_definitions(cwd) }
        });
        let tasks = vec![
            cx.spawn(async move |this, cx| {
                let models = models.await;
                let _ = this.update(cx, |this, cx| {
                    this.models = Some(models);
                    cx.notify();
                });
            }),
            cx.spawn(async move |this, cx| {
                let definitions = definitions.await;
                let _ = this.update(cx, |this, cx| {
                    this.definitions = definitions;
                    cx.notify();
                });
            }),
        ];

        let doc_now = doc.read(cx);
        let shown = (doc_now.scope().to_vec(), doc_now.selection().clone());
        let mut this = Inspector {
            doc,
            cwd,
            focus: cx.focus_handle(),
            lines,
            areas,
            shown,
            models: None,
            definitions: Vec::new(),
            mcp: Mcp::Idle,
            mcp_task: None,
            model_field: Rc::default(),
            picker: None,
            picker_closed: None,
            menu: None,
            menu_closed: None,
            tools: None,
            tool_search,
            report_open: false,
            adding_destination: false,
            dest_inputs: Vec::new(),
            dest_keys: Vec::new(),
            arg_inputs: Vec::new(),
            arg_keys: Vec::new(),
            new_arg,
            _tasks: tasks,
            list_subscriptions: Vec::new(),
            targets: Rc::default(),
            _subscriptions: subscriptions,
        };
        this.sync(true, window, cx);
        this
    }

    /// For scripted screenshots: the sheet open (`"tools"`, `"report"` or
    /// null) and the window-px centres of the controls a script clicks, from
    /// the last paint: `tool-chip`, `tools-back`, `report-back`,
    /// `server:<name>`, `destination:<server>`, `add-destination`.
    #[cfg(automation)]
    pub fn automation_state(&self, _: &App) -> Json {
        let sheet = if self.tools.is_some() {
            Json::from("tools")
        } else if self.report_open {
            Json::from("report")
        } else {
            Json::Null
        };
        let targets: Map<String, Json> = self
            .targets
            .borrow()
            .iter()
            .map(|(name, bounds)| (name.to_string(), serde_json::json!([f32::from(bounds.center().x), f32::from(bounds.center().y)])))
            .collect();
        serde_json::json!({ "sheet": sheet, "targets": targets })
    }

    /// Records where its parent is painted as automation target `name`.
    pub(super) fn probe(&self, name: impl Into<SharedString>) -> AnyElement {
        let targets = self.targets.clone();
        let name = name.into();
        canvas(move |bounds, _, _| targets.borrow_mut().push((name, bounds)), |_, _, _, _| {}).absolute().size_full().into_any_element()
    }

    /// Esc inside the inspector: close an open sheet/picker/menu. `false` when nothing was open.
    pub fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = if self.picker.take().is_some() {
            self.picker_closed = Some(Instant::now());
            true
        } else if self.menu.take().is_some() {
            true
        } else if self.adding_destination {
            self.adding_destination = false;
            true
        } else if self.report_open {
            self.report_open = false;
            true
        } else {
            self.tools.take().is_some()
        };
        if closed {
            cx.notify();
        }
        closed
    }

    // Changes.

    pub(super) fn edit_node(&self, id: &NodeId, change: impl FnOnce(&mut NodeKind), cx: &mut Context<Self>) {
        self.doc.update(cx, |doc, cx| doc.update_node(id, None, change, cx));
    }

    pub(super) fn edit_agent(&self, id: &NodeId, change: impl FnOnce(&mut AgentNode), cx: &mut Context<Self>) {
        self.edit_node(
            id,
            |kind| {
                if let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = kind {
                    change(agent);
                }
            },
            cx,
        );
    }

    pub(super) fn select(&self, id: &NodeId, cx: &mut Context<Self>) {
        self.doc.update(cx, |doc, cx| doc.select(Selection::node(id.clone()), cx));
    }

    fn set_effort(&self, id: &NodeId, effort: Option<Effort>, cx: &mut Context<Self>) {
        self.edit_agent(
            id,
            |agent| {
                agent.effort = effort;
                agent.model = strip_effort(agent.model.trim()).to_owned();
            },
            cx,
        );
    }

    fn set_model(&self, id: &NodeId, picked: &str, cx: &mut Context<Self>) {
        self.edit_agent(id, |agent| agent.model = if picked.is_empty() { String::new() } else { with_suffix(&agent.model, picked) }, cx);
    }

    fn add_arg(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.doc.read(cx).selection().single_node().cloned() else { return };
        if key.is_empty() {
            return;
        }
        self.edit_node(
            &id,
            |kind| {
                if let NodeKind::McpTool { args, .. } = kind {
                    args.entry(key).or_insert_with(|| Json::String(String::new()));
                }
            },
            cx,
        );
        self.new_arg.update(cx, |state, cx| state.set_value("", window, cx));
    }

    // Following the doc.

    fn doc_event(&mut self, event: &DocEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, DocEvent::Saved) {
            return;
        }
        let doc = self.doc.read(cx);
        let now = (doc.scope().to_vec(), doc.selection().clone());
        let fresh = now != self.shown;
        if fresh {
            let node = now.1.single_node().cloned();
            // A Report node opens its sheet; anything else closes it.
            self.report_open = node
                .as_ref()
                .and_then(|id| doc.node(id))
                .is_some_and(|node| matches!(node.kind, NodeKind::ReportToYou(_)));
            self.shown = now;
            self.picker = None;
            self.menu = None;
            self.adding_destination = false;
            if self.tools.as_ref().is_some_and(|sheet| Some(&sheet.node) != node.as_ref()) {
                self.tools = None;
            }
        }
        // The sheet goes with its agent (deleted, or no longer an agent).
        if let Some(sheet) = &self.tools
            && self.doc.read(cx).node(&sheet.node).is_none_or(|node| node.kind.agent().is_none())
        {
            self.tools = None;
        }
        self.sync(fresh, window, cx);
        cx.notify();
    }

    fn snapshot(&self, cx: &App) -> Snapshot {
        let doc = self.doc.read(cx);
        let node = doc.selection().single_node().and_then(|id| doc.node(id)).map(|node| (node.id.clone(), node.kind.clone()));
        let swarm = match &node {
            Some((_, NodeKind::Swarm { swarm })) => doc.flow().swarms.get(swarm).map(|found| (swarm.clone(), found.name.clone())),
            _ => None,
        };
        Snapshot { node, meta: FlowMeta::of(doc.flow()), swarm }
    }

    /// Fill the fields from the doc. `force` (a new selection) sets every
    /// field; otherwise the field being typed into keeps its text while it
    /// still means what the doc holds.
    fn sync(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let snap = self.snapshot(cx);
        let mut lines = Vec::new();
        for (slot, state) in &self.lines {
            let Some(model) = snap.text(*slot) else { continue };
            let input = state.read(cx);
            let current = input.value();
            if current.as_ref() == model {
                continue;
            }
            if !force && input.focus_handle(cx).is_focused(window) && snap.agrees(*slot, &current) {
                continue;
            }
            lines.push((state.clone(), model));
        }
        let mut areas = Vec::new();
        for (slot, state) in &self.areas {
            let Some(model) = snap.text(*slot) else { continue };
            let input = state.read(cx);
            let current = input.value();
            if current.as_ref() == model {
                continue;
            }
            if !force && input.focus_handle(cx).is_focused(window) && snap.agrees(*slot, &current) {
                continue;
            }
            areas.push((state.clone(), model));
        }
        for (state, model) in lines {
            state.update(cx, |state, cx| state.set_value(model, window, cx));
        }
        for (state, model) in areas {
            state.update(cx, |state, cx| state.set_value(model, window, cx));
        }
        self.sync_lists(&snap, force, window, cx);
    }

    /// The per-row inputs: destinations' channels, an MCP tool's arguments.
    fn sync_lists(&mut self, snap: &Snapshot, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, kind)) = &snap.node else { return };
        match kind {
            NodeKind::ReportToYou(report) => {
                let keys: Vec<String> = report
                    .destinations
                    .iter()
                    .map(|dest| report_sheet::arg_key(dest, self.mcp.tool(&dest.server, &dest.tool)))
                    .collect();
                let values: Vec<String> =
                    report.destinations.iter().zip(&keys).map(|(dest, key)| dest.args.get(key).map(json_text).unwrap_or_default()).collect();
                self.fill_list(List::Destination, &keys, &values, |_, text| Some(text.to_owned()), force, window, cx);
                self.dest_keys = keys;
            }
            NodeKind::McpTool { server, tool, args, .. } => {
                let info = self.mcp.tool(server, tool).cloned();
                let keys = arg_keys(info.as_ref(), args);
                let types: Vec<Option<String>> = {
                    let props = schema_props(info.as_ref());
                    keys.iter().map(|key| props.iter().find(|(name, _)| name == key).and_then(|(_, ty)| ty.clone())).collect()
                };
                let values: Vec<String> = keys.iter().map(|key| args.get(key).map(json_text).unwrap_or_default()).collect();
                // What the text would store, shown back (`1 ` is `1`).
                let normal = |ix: usize, text: &str| -> Option<String> {
                    (!text.is_empty()).then(|| json_text(&json_value(text, types.get(ix).and_then(Option::as_deref))))
                };
                self.fill_list(List::Arg, &keys, &values, normal, force, window, cx);
                self.arg_keys = keys;
            }
            _ => {}
        }
    }

    /// Fill a list's inputs, making the missing ones. A focused input keeps
    /// text whose `normal` form is what the doc holds.
    #[allow(clippy::too_many_arguments)]
    fn fill_list(
        &mut self,
        list: List,
        keys: &[String],
        values: &[String],
        normal: impl Fn(usize, &str) -> Option<String>,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old_keys = match list {
            List::Destination => &self.dest_keys,
            List::Arg => &self.arg_keys,
        };
        let rekeyed = old_keys.as_slice() != keys;
        let have = match list {
            List::Destination => self.dest_inputs.len(),
            List::Arg => self.arg_inputs.len(),
        };
        for ix in have..keys.len() {
            let state = cx.new(|cx| InputState::new(window, cx));
            self.list_subscriptions.push(cx.subscribe_in(&state, window, move |this, state, event: &InputEvent, window, cx| {
                let text = state.read(cx).value().to_string();
                this.list_event(list, ix, text, event, window, cx);
            }));
            match list {
                List::Destination => self.dest_inputs.push(state),
                List::Arg => self.arg_inputs.push(state),
            }
        }
        let inputs = match list {
            List::Destination => self.dest_inputs.clone(),
            List::Arg => self.arg_inputs.clone(),
        };
        for (ix, (key, value)) in keys.iter().zip(values).enumerate() {
            let state = &inputs[ix];
            let input = state.read(cx);
            let current = input.value().to_string();
            let keep = !force
                && !rekeyed
                && input.focus_handle(cx).is_focused(window)
                && normal(ix, &current).unwrap_or_default() == *value;
            let set = current != *value && !keep;
            if !set && !rekeyed {
                continue;
            }
            state.update(cx, |state, cx| {
                if rekeyed {
                    state.set_placeholder(key.clone(), window, cx);
                }
                if set {
                    state.set_value(value.clone(), window, cx);
                }
            });
        }
    }

    fn slot_event(&mut self, slot: Slot, text: String, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => self.commit(slot, text, cx),
            // Enter is done editing: leave the field, which shows what was stored.
            InputEvent::PressEnter { .. } if Slot::LINES.contains(&slot) => self.focus.focus(window, cx),
            InputEvent::Blur => self.sync(false, window, cx),
            _ => {}
        }
    }

    fn commit(&mut self, slot: Slot, text: String, cx: &mut Context<Self>) {
        if slot.is_flow() {
            self.doc.update(cx, |doc, cx| doc.update_meta(Some(slot.key()), |meta| put_meta(slot, &text, meta), cx));
            return;
        }
        let doc = self.doc.read(cx);
        let Some(id) = doc.selection().single_node().cloned() else { return };
        if slot == Slot::SwarmName {
            let Some(NodeKind::Swarm { swarm }) = doc.node(&id).map(|node| node.kind.clone()) else { return };
            self.doc.update(cx, |doc, cx| doc.rename_swarm(&swarm, text, cx));
            return;
        }
        self.doc.update(cx, |doc, cx| doc.update_node(&id, Some(slot.key()), |kind| put_node(slot, &text, kind), cx));
    }

    fn list_event(&mut self, list: List, ix: usize, text: String, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {}
            InputEvent::PressEnter { .. } => {
                self.focus.focus(window, cx);
                return;
            }
            InputEvent::Blur => {
                self.sync(false, window, cx);
                return;
            }
            _ => return,
        }
        let Some(id) = self.doc.read(cx).selection().single_node().cloned() else { return };
        match list {
            List::Destination => {
                let Some(key) = self.dest_keys.get(ix).cloned() else { return };
                self.doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        Some(row_key(&DEST_KEYS, ix)),
                        |kind| {
                            if let NodeKind::ReportToYou(report) = kind
                                && let Some(dest) = report.destinations.get_mut(ix)
                            {
                                put_arg(&mut dest.args, &key, &text, Some("string"));
                            }
                        },
                        cx,
                    )
                });
            }
            List::Arg => {
                let Some(key) = self.arg_keys.get(ix).cloned() else { return };
                let ty = match self.doc.read(cx).node(&id).map(|node| &node.kind) {
                    Some(NodeKind::McpTool { server, tool, .. }) => {
                        schema_props(self.mcp.tool(server, tool)).into_iter().find(|(name, _)| *name == key).and_then(|(_, ty)| ty)
                    }
                    _ => None,
                };
                self.doc.update(cx, |doc, cx| {
                    doc.update_node(
                        &id,
                        Some(row_key(&ARG_KEYS, ix)),
                        |kind| {
                            if let NodeKind::McpTool { args, .. } = kind {
                                put_arg(args, &key, &text, ty.as_deref());
                            }
                        },
                        cx,
                    )
                });
            }
        }
    }

    // Loading.

    fn ensure_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.mcp, Mcp::Idle) {
            return;
        }
        self.mcp = Mcp::Loading;
        let cwd = self.cwd.clone().or_else(|| std::env::current_dir().ok());
        let work = cx.background_executor().spawn(async move {
            match cwd {
                Some(cwd) => native::mcp_tools(&cwd).map_err(|err| format!("MCP servers can't be read: {err:#}")),
                None => Err("No project folder to read MCP servers for.".to_owned()),
            }
        });
        self.mcp_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.mcp = match result {
                    Ok(servers) => Mcp::Ready(servers),
                    Err(err) => Mcp::Failed(err.into()),
                };
                this.mcp_task = None;
                this.sync(false, window, cx);
                cx.notify();
            });
        }));
    }

    // Popups.

    pub(super) fn open_tools(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.picker = None;
        self.tools = Some(ToolsSheet::new(node));
        self.tool_search.update(cx, |search, cx| search.set_value("", window, cx));
        self.ensure_mcp(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        let just_closed = self.menu_closed.take().is_some_and(|(closed, at)| closed == menu && at.elapsed() < REOPEN);
        self.menu = if self.menu == Some(menu) || just_closed { None } else { Some(menu) };
        cx.notify();
    }

    fn toggle_picker(&mut self, node: NodeId, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if self.picker.take().is_some() {
            cx.notify();
            return;
        }
        if self.picker_closed.take().is_some_and(|at| at.elapsed() < REOPEN) {
            return;
        }
        let models = match &self.models {
            None => {
                cx.emit(InspectorEvent::Notice("The models are still loading.".into()));
                return;
            }
            Some(Err(err)) => {
                cx.emit(InspectorEvent::Notice(err.clone()));
                return;
            }
            Some(Ok(models)) => models,
        };
        let Some(agent) = self.doc.read(cx).node(&node).and_then(|node| node.kind.agent()) else { return };
        let current: Arc<str> = strip_effort(agent.model.trim()).into();
        let roles: Arc<str> = "Roles".into();
        let mut list: Vec<ModelInfo> =
            ROLES.iter().map(|role| ModelInfo { id: (*role).into(), name: (*role).into(), provider: Some(roles.clone()) }).collect();
        list.push(ModelInfo { id: "".into(), name: "Parent's model".into(), provider: Some(roles) });
        list.extend(models.iter().cloned());
        let anchor = self.model_field.get();
        let picker = cx.new(|cx| ModelPicker::new(list, Some(current), anchor, window, cx));
        let subscription = cx.subscribe_in(&picker, window, move |this, picker, event: &ModelPickerEvent, _, cx| {
            if !this.picker.as_ref().is_some_and(|(open, _)| open == picker) {
                return;
            }
            if let ModelPickerEvent::Selected(id) = event {
                this.set_model(&node, id, cx);
            }
            this.picker = None;
            this.picker_closed = Some(Instant::now());
            cx.notify();
        });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    // Fields.

    fn line_state(&self, slot: Slot) -> Option<&Entity<InputState>> {
        self.lines.iter().find(|(known, _)| *known == slot).map(|(_, state)| state)
    }

    fn line(&self, slot: Slot, mono: bool, t: &Tokens, window: &Window, cx: &Context<Self>) -> Div {
        let Some(state) = self.line_state(slot) else { return div() };
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        field_box(FIELD_H, focused, t).w_full().child(
            div()
                .flex_1()
                .min_w_0()
                .when(mono, |field| field.font_family(t.mono_font.clone()))
                .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(TEXT))),
        )
    }

    /// A short centred field at the end of a row.
    fn number(&self, slot: Slot, t: &Tokens, window: &Window, cx: &Context<Self>) -> Div {
        let Some(state) = self.line_state(slot) else { return div() };
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        field_box(ROW_FIELD_H, focused, t).flex_none().w(px(NUMBER_W)).px(px(8.)).child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(t.mono_font.clone())
                .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(TEXT)).text_center()),
        )
    }

    fn area(&self, slot: Slot, t: &Tokens, window: &Window, cx: &Context<Self>) -> Div {
        let Some((_, state)) = self.areas.iter().find(|(known, _)| *known == slot) else { return div() };
        let focused = state.read(cx).focus_handle(cx).is_focused(window);
        div()
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(t.flow.node_bg)
            .border_1()
            .border_color(if focused { t.accent_border } else { t.border_strong })
            .child(div().mx(px(-4.)).child(Textarea::new(state).appearance(false).xsmall().text_size(px(TEXT))))
    }

    /// A field that opens a menu of `items` below it.
    #[allow(clippy::too_many_arguments)]
    fn dropdown(
        &self,
        menu: Menu,
        current: SharedString,
        mono: bool,
        width: Option<f32>,
        items: impl FnOnce() -> Vec<MenuItem>,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Div {
        let open = self.menu == Some(menu);
        let hover = t.hover_bg;
        let height = if width.is_some() { ROW_FIELD_H } else { FIELD_H };
        let trigger = field_box(height, open, t)
            .w_full()
            .id(("flow-insp-dropdown", menu.key()))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_menu(menu, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(mono, |text| text.font_family(t.mono_font.clone()))
                    .text_size(px(TEXT))
                    .text_color(t.text)
                    .child(current),
            )
            .child(Icon::new(IconName::ChevronDown).size(px(13.)).text_color(t.text_muted));
        div()
            .relative()
            .map(|field| match width {
                Some(width) => field.flex_none().w(px(width)),
                None => field.w_full(),
            })
            .child(trigger)
            .when(open, |field| field.child(self.popover(menu, items(), width.unwrap_or(MENU_W), height + 4., false, t, cx)))
    }

    /// The open menu's card, floating over everything below `top`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn popover(&self, menu: Menu, items: Vec<MenuItem>, width: f32, top: f32, right: bool, t: &Tokens, cx: &Context<Self>) -> Div {
        let hover = t.hover_bg;
        let card = v_flex()
            .id(("flow-insp-menu", menu.key()))
            .w(px(width))
            .max_h(px(MENU_MAX_H))
            .overflow_y_scroll()
            .p(px(4.))
            .rounded(px(10.))
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .occlude()
            .on_mouse_down_out(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.menu == Some(menu) {
                    this.menu = None;
                    this.menu_closed = Some((menu, Instant::now()));
                    cx.notify();
                }
            }))
            .children(items.into_iter().enumerate().map(|(ix, item)| {
                h_flex()
                    .id(("flow-insp-menu-item", ix))
                    .w_full()
                    .h(px(28.))
                    .flex_none()
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(6.))
                    .text_size(px(TEXT))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(item.mono, |text| text.font_family(t.mono_font.clone()))
                            .text_color(if item.act.is_some() { t.text } else { t.text_muted })
                            .child(item.label),
                    )
                    .when(item.selected, |row| row.child(Icon::new(IconName::Check).size(px(13.)).text_color(t.accent)))
                    .when_some(item.act, |row, act| {
                        row.cursor_pointer().hover(move |style| style.bg(hover)).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.menu = None;
                            act(this, window, cx);
                            cx.notify();
                        }))
                    })
            }));
        div()
            .absolute()
            .top(px(top))
            .w(px(width))
            .map(|anchor| if right { anchor.right_0() } else { anchor.left_0() })
            .child(deferred(anchored().snap_to_window_with_margin(px(8.)).child(card)).with_priority(1))
    }

    // Sections.

    fn header(&self, tile: AnyElement, title: SharedString, subtitle: SharedString, delete: bool, t: &Tokens, cx: &Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(12.))
            .child(tile)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(16.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(title),
                    )
                    .child(div().truncate().text_size(px(SMALL)).text_color(t.text_muted).child(subtitle)),
            )
            .when(delete, |header| {
                header.child(
                    icon_button("flow-insp-delete", IconName::Trash, t)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.doc.update(cx, |doc, cx| doc.delete_selection(cx)))),
                )
            })
    }

    fn node_tile(kind: &NodeKind, t: &Tokens) -> AnyElement {
        if matches!(kind, NodeKind::Agent(_) | NodeKind::Swarm { .. }) {
            return kind_glyph(kind, TILE, t);
        }
        let (head, _) = group_colors(geometry::group(kind), t);
        div()
            .flex_none()
            .size(px(TILE))
            .rounded(px(TILE * 0.25))
            .bg(head)
            .flex()
            .items_center()
            .justify_center()
            .child(kind_glyph(kind, 17., t))
            .into_any_element()
    }

    fn body(children: Vec<AnyElement>) -> AnyElement {
        v_flex()
            .id("flow-inspector-body")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(PAD))
            .pt(px(18.))
            .pb(px(24.))
            .gap(px(SECTION_GAP))
            .children(children)
            .into_any_element()
    }

    fn render_node(&self, doc: &FlowDoc, node: &Node, t: &Tokens, window: &Window, cx: &Context<Self>) -> AnyElement {
        let title = geometry::title(&doc.flow().swarms, &node.kind);
        let subtitle = subtitle(doc, &node.kind, &title);
        let mut items = vec![self.header(Self::node_tile(&node.kind, t), title.into(), subtitle.into(), true, t, cx).into_any_element()];
        let problems = doc.node_problems(&node.id);
        if !problems.is_empty() {
            items.push(problem_lines(&problems, t).into_any_element());
        }
        let id = &node.id;
        match &node.kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => items.extend(self.agent_form(doc, id, agent, t, window, cx)),
            NodeKind::ReportToYou(report) => items.extend(self.report_summary(report, t, cx)),
            kind => items.extend(self.kind_form(doc, id, kind, t, window, cx)),
        }
        Self::body(items)
    }

    fn agent_form(&self, doc: &FlowDoc, id: &NodeId, agent: &AgentNode, t: &Tokens, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        vec![
            section("Role name", None, self.line(Slot::Role, false, t, window, cx), t).into_any_element(),
            section(
                "Model",
                None,
                v_flex().w_full().gap(px(8.)).child(self.model_field(id, agent, t, cx)).child(self.effort_row(id, agent, t, cx)),
                t,
            )
            .into_any_element(),
            section("Purpose", Some(purpose_hint(doc, id).into()), self.area(Slot::Purpose, t, window, cx), t).into_any_element(),
            section("Instructions", Some("optional".into()), self.area(Slot::Instructions, t, window, cx), t).into_any_element(),
            section("Tools", None, self.tool_chips(id, agent, t, cx), t).into_any_element(),
            {
                let id = id.clone();
                section(
                    "Guards",
                    Some("this agent and its copies".into()),
                    self.guards_field(Menu::Guards, &agent.guards, move |this, refs, cx| this.edit_agent(&id, |agent| agent.guards = refs, cx), t, cx),
                    t,
                )
                .into_any_element()
            },
            row("Based on", self.based_on(id, agent, t, cx), t).into_any_element(),
            self.limits(id, agent, t, window, cx).into_any_element(),
            self.connections(doc, id, t, cx).into_any_element(),
        ]
    }

    fn model_field(&self, id: &NodeId, agent: &AgentNode, t: &Tokens, cx: &Context<Self>) -> Div {
        let selector = strip_effort(agent.model.trim());
        let badge = |glyph: AnyElement| {
            div()
                .flex_none()
                .size(px(BADGE))
                .rounded_full()
                .bg(t.flow.canvas_bg)
                .flex()
                .items_center()
                .justify_center()
                .child(glyph)
                .into_any_element()
        };
        let (glyph, text, provider): (Option<AnyElement>, SharedString, SharedString) = if selector.is_empty() {
            (None, "parent's model".into(), SharedString::default())
        } else if selector.starts_with('@') {
            (Some(badge(Icon::new(IconName::Users).size(px(10.)).text_color(t.text).into_any_element())), selector.to_owned().into(), "Role".into())
        } else {
            let provider = selector.split_once('/').map(|(provider, _)| provider);
            let glyph = match provider_logo::logo(selector, None) {
                Some(path) => svg().path(path).size(px(11.)).text_color(t.text).into_any_element(),
                None => {
                    let initial: String = provider.unwrap_or(selector).chars().take(1).flat_map(char::to_uppercase).collect();
                    div().text_size(px(9.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(initial).into_any_element()
                }
            };
            (Some(badge(glyph)), geometry::model_label(selector).into(), provider.map(provider_title).unwrap_or_default().into())
        };
        let blank = selector.is_empty();
        let bounds = self.model_field.clone();
        let hover = t.hover_bg;
        let id = id.clone();
        div()
            .relative()
            .w_full()
            .child(
                field_box(FIELD_H, self.picker.is_some(), t)
                    .w_full()
                    .id("flow-insp-model")
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.toggle_picker(id.clone(), window, cx)))
                    .children(glyph)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(TEXT))
                            .text_color(if blank { t.text_muted } else { t.text })
                            .child(text),
                    )
                    .when(!provider.is_empty(), |field| {
                        field.child(div().flex_none().text_size(px(SMALL)).text_color(t.text_muted).child(provider))
                    })
                    .child(Icon::new(IconName::ChevronDown).size(px(13.)).text_color(t.text_muted)),
            )
            .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
    }

    /// low / medium / high / xhigh, `max` while chosen, and ⋯ for max and
    /// the model's default.
    fn effort_row(&self, id: &NodeId, agent: &AgentNode, t: &Tokens, cx: &Context<Self>) -> Div {
        let effort = geometry::agent_effort(agent);
        let mut levels = EFFORTS.to_vec();
        if effort == Some(Effort::Max) {
            levels.push((Effort::Max, "max"));
        }
        let open = self.menu == Some(Menu::Effort);
        let hover_text = t.text_secondary;
        let hover = t.hover_bg;
        let segments = levels.into_iter().enumerate().map(|(ix, (level, word))| {
            let active = effort == Some(level);
            let id = id.clone();
            div()
                .id(("flow-insp-effort", ix))
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(px(TEXT))
                .map(|segment| {
                    if active {
                        segment.bg(t.border_strong).text_color(t.text).font_weight(FontWeight::MEDIUM)
                    } else {
                        segment
                            .text_color(t.text_muted)
                            .cursor_pointer()
                            .hover(move |style| style.text_color(hover_text))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_effort(&id, Some(level), cx)))
                    }
                })
                .child(word)
        });
        let more = div()
            .id("flow-insp-effort-more")
            .flex_none()
            .w(px(26.))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .when(open, |more| more.bg(hover))
            .hover(move |style| style.bg(hover))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Effort, cx)))
            .child(Icon::new(IconName::Ellipsis).size(px(14.)).text_color(t.text_muted));
        let items = || {
            let max_id = id.clone();
            let default_id = id.clone();
            vec![
                MenuItem::new("max", effort == Some(Effort::Max), move |this, _, cx| this.set_effort(&max_id, Some(Effort::Max), cx)),
                MenuItem::new("Model default", effort.is_none(), move |this, _, cx| this.set_effort(&default_id, None, cx)),
            ]
        };
        div()
            .relative()
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .h(px(ROW_FIELD_H))
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(8.))
                    .bg(t.flow.node_bg)
                    .children(segments)
                    .child(more),
            )
            .when(open, |row| row.child(self.popover(Menu::Effort, items(), 160., ROW_FIELD_H + 4., true, t, cx)))
    }

    fn tool_chips(&self, id: &NodeId, agent: &AgentNode, t: &Tokens, cx: &Context<Self>) -> Div {
        let mut chips: Vec<(String, bool)> = match &agent.tools.mcp {
            McpGrants::All => vec![("All MCP".to_owned(), true)],
            McpGrants::Some(servers) => servers.keys().map(|server| (format!("{} (MCP)", geometry::title_case(server)), true)).collect(),
        };
        chips.extend(CHIPS.iter().map(|(builtin, name)| ((*name).to_owned(), agent.tools.builtin.contains(builtin))));
        let hover = t.hover_bg;
        h_flex().w_full().flex_wrap().gap(px(6.)).children(chips.into_iter().enumerate().map(|(ix, (name, on))| {
            let id = id.clone();
            div()
                .id(("flow-insp-chip", ix))
                .flex_none()
                .h(px(24.))
                .px(px(11.))
                .flex()
                .items_center()
                .rounded_full()
                .border_1()
                .text_size(px(SMALL))
                .cursor_pointer()
                .map(|chip| {
                    if on {
                        chip.bg(t.accent_tint).border_color(t.accent.opacity(0.5)).text_color(accent_ink(t))
                    } else {
                        chip.bg(t.flow.node_bg).border_color(t.border_strong).text_color(t.text_muted).hover(move |style| style.bg(hover))
                    }
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_tools(id.clone(), window, cx)))
                .child(name)
                .when(ix == 0, |chip| chip.child(self.probe("tool-chip")))
        }))
    }

    /// The guards `refs` turn on (a node's or the flow's): a chip each (×
    /// takes it off), and Add guard, a menu of the user's guards (built-in
    /// packs, project and personal files) to tick on and off.
    fn guards_field(
        &self,
        menu: Menu,
        refs: &[GuardRef],
        set: impl Fn(&mut Inspector, Vec<GuardRef>, &mut Context<Inspector>) + 'static,
        t: &Tokens,
        cx: &Context<Self>,
    ) -> Div {
        let set = Rc::new(set);
        let library = GuardLibrary::try_global(cx);
        let library = library.as_ref().map(|library| library.read(cx));
        let name_of = |guard_ref: &GuardRef| -> (SharedString, bool) {
            match guard_ref {
                GuardRef::Id(id) => match library.and_then(|library| library.guard(id)) {
                    Some(guard) => (guard.name.clone().into(), true),
                    // Unknown until the library loads, or gone.
                    None => (id.clone().into(), library.is_none_or(|library| !library.is_loaded())),
                },
                GuardRef::Inline { name, .. } => (format!("{name} · in this flow").into(), true),
            }
        };
        let hover = t.hover_bg;
        let chips = refs.iter().enumerate().map(|(ix, guard_ref)| {
            let (name, known) = name_of(guard_ref);
            let set = set.clone();
            let rest: Vec<GuardRef> = refs.iter().enumerate().filter(|(other, _)| *other != ix).map(|(_, kept)| kept.clone()).collect();
            let color = if known { accent_ink(t) } else { t.warning };
            h_flex()
                .flex_none()
                .h(px(24.))
                .pl(px(9.))
                .pr(px(3.))
                .gap(px(5.))
                .rounded_full()
                .border_1()
                .bg(if known { t.accent_tint } else { t.warning.opacity(0.10) })
                .border_color(if known { t.accent.opacity(0.5) } else { t.warning.opacity(0.5) })
                .text_size(px(SMALL))
                .text_color(color)
                .child(Icon::new(if known { IconName::ShieldCheck } else { IconName::TriangleAlert }).size(px(12.)))
                .child(name)
                .child(
                    div()
                        .id(("flow-insp-guard-remove", menu.key() * 64 + ix))
                        .size(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .cursor_pointer()
                        .tab_index(0)
                        .focus_visible(move |style| style.bg(hover))
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| set(this, rest.clone(), cx)))
                        .child(Icon::new(IconName::X).size(px(11.))),
                )
        });
        let open = self.menu == Some(menu);
        let add = div()
            .relative()
            .flex_none()
            .child(
                h_flex()
                    .id(("flow-insp-guard-add", menu.key()))
                    .h(px(24.))
                    .px(px(10.))
                    .gap(px(5.))
                    .rounded_full()
                    .border_1()
                    .border_dashed()
                    .border_color(t.border_strong)
                    .text_size(px(SMALL))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |style| style.bg(hover))
                    .hover(move |style| style.bg(hover))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_menu(menu, cx)))
                    .child(Icon::new(IconName::Plus).size(px(12.)))
                    .child("Add guard")
                    .child(self.probe(if menu == Menu::Guards { "guard-add" } else { "flow-guard-add" })),
            )
            .when(open, |add| {
                let items: Vec<MenuItem> = library
                    .map(|library| {
                        library
                            .catalog()
                            .guards
                            .iter()
                            .map(|guard| {
                                let on = refs.iter().any(|known| matches!(known, GuardRef::Id(id) if **id == *guard.id));
                                let id = guard.id.to_string();
                                let refs = refs.to_vec();
                                let set = set.clone();
                                let label = format!("{} · {}", guard.name, crate::guards::kind_title(guard.kind));
                                MenuItem::new(label, on, move |this, _, cx| {
                                    let mut refs = refs.clone();
                                    if on {
                                        refs.retain(|known| !matches!(known, GuardRef::Id(known) if *known == id));
                                    } else {
                                        refs.push(GuardRef::Id(id.clone()));
                                    }
                                    set(this, refs, cx);
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                add.child(self.popover(menu, items, MENU_W + 40., 28., false, t, cx))
            });
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(h_flex().w_full().flex_wrap().gap(px(6.)).children(chips).child(add))
            .when(refs.is_empty(), |field| {
                field.child(note(
                    if menu == Menu::Guards {
                        "On top of the flow's guards and your own (Settings › Guards)."
                    } else {
                        "Guards every agent of this flow runs with, on top of your own (Settings › Guards)."
                    },
                    t,
                ))
            })
    }

    fn based_on(&self, id: &NodeId, agent: &AgentNode, t: &Tokens, cx: &Context<Self>) -> Div {
        let current: SharedString = agent.definition.clone().unwrap_or_else(|| "None".to_owned()).into();
        let items = || {
            let mut names = self.definitions.clone();
            if let Some(definition) = &agent.definition
                && !names.contains(definition)
            {
                names.push(definition.clone());
            }
            let none_id = id.clone();
            let mut items =
                vec![MenuItem::new("None", agent.definition.is_none(), move |this, _, cx| this.edit_agent(&none_id, |agent| agent.definition = None, cx))];
            items.extend(names.into_iter().map(|name| {
                let id = id.clone();
                let selected = agent.definition.as_deref() == Some(name.as_str());
                let label = name.clone();
                MenuItem::new(label, selected, move |this, _, cx| {
                    let name = name.clone();
                    this.edit_agent(&id, |agent| agent.definition = Some(name), cx);
                })
            }));
            items
        };
        self.dropdown(Menu::BasedOn, current, false, Some(ROW_MENU_W), items, t, cx)
    }

    fn limits(&self, id: &NodeId, agent: &AgentNode, t: &Tokens, window: &Window, cx: &Context<Self>) -> Div {
        let own = agent.limits.own_worktree;
        let merge = agent.limits.merge.map(|merge| match merge {
            MergeMode::Patch => 0,
            MergeMode::Markers => 1,
            MergeMode::Review => 2,
        });
        let own_id = id.clone();
        let merge_id = id.clone();
        v_flex()
            .w_full()
            .gap(px(8.))
            .child(label("Limits", t).mb(px(1.)))
            .child(row("Copies at once", self.number(Slot::Copies, t, window, cx), t))
            .child(row("Budget per task", self.number(Slot::Budget, t, window, cx), t))
            .child(row(
                "Own copy of the repo",
                switch(own, t).id("flow-insp-own").cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.edit_agent(&own_id, |agent| agent.limits.own_worktree = !agent.limits.own_worktree, cx)
                })),
                t,
            ))
            .when(own, |limits| {
                limits.child(row(
                    "Merge back",
                    div().flex_none().w(px(200.)).child(segmented(
                        "flow-insp-merge",
                        &["Patch", "Markers", "Review"],
                        merge,
                        ROW_FIELD_H,
                        move |this, ix, cx| {
                            let mode = [MergeMode::Patch, MergeMode::Markers, MergeMode::Review][ix];
                            this.edit_agent(&merge_id, |agent| agent.limits.merge = Some(mode), cx);
                        },
                        t,
                        cx,
                    )),
                    t,
                ))
            })
    }

    fn connections(&self, doc: &FlowDoc, id: &NodeId, t: &Tokens, cx: &Context<Self>) -> Div {
        let rows = [
            ("Gets work from", t.flow.delegate, Link::From(WireKind::HandsWorkTo)),
            ("Hands work to", t.flow.delegate, Link::To(WireKind::HandsWorkTo)),
            ("Can talk to", t.flow.talk, Link::Talk),
            ("Results go to", t.flow.data, Link::To(WireKind::Results)),
        ];
        v_flex().w_full().child(label("Connections", t).mb(px(4.))).children(rows.into_iter().enumerate().map(|(row_ix, (name, color, link))| {
            let others = linked(doc, id, link);
            h_flex()
                .w_full()
                .min_h(px(24.))
                .gap(px(8.))
                .child(div().flex_none().size(px(7.)).rounded_full().bg(color))
                .child(div().flex_none().text_size(px(TEXT)).text_color(t.text_muted).child(name))
                .child(self.links(row_ix, others, t, cx))
        }))
    }

    /// Other nodes' names, comma-joined; a click selects one.
    fn links(&self, row_ix: usize, others: Vec<(NodeId, String)>, t: &Tokens, cx: &Context<Self>) -> Div {
        let accent = t.accent;
        let last = others.len().saturating_sub(1);
        h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .justify_end()
            .text_size(px(TEXT))
            .when(others.is_empty(), |links| links.child(div().text_color(faint(t)).child("—")))
            .children(others.into_iter().enumerate().map(|(ix, (other, name))| {
                h_flex()
                    .child(
                        div()
                            .id(("flow-insp-link", row_ix * 256 + ix))
                            .text_color(t.text)
                            .cursor_pointer()
                            .hover(move |style| style.text_color(accent))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(&other, cx)))
                            .child(name),
                    )
                    .when(ix < last, |link| link.child(div().text_color(t.text_muted).pr(px(4.)).child(",")))
            }))
    }

    fn kind_form(&self, doc: &FlowDoc, id: &NodeId, kind: &NodeKind, t: &Tokens, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        match kind {
            NodeKind::Branch { condition } => out.extend(self.condition_fields(id, condition, t, window, cx)),
            NodeKind::Parallel { lanes } => {
                let id = id.clone();
                let set = move |this: &mut Inspector, lanes: u8, cx: &mut Context<Inspector>| set_port_count(this, &id, lanes, cx);
                out.push(row("Lanes", stepper("flow-insp-lanes", *lanes, 2, 8, set, t, cx), t).into_any_element());
                out.push(note("Hands the task to every lane at once.", t).into_any_element());
            }
            NodeKind::WaitForAll { inputs } => {
                let id = id.clone();
                let set = move |this: &mut Inspector, inputs: u8, cx: &mut Context<Inspector>| set_port_count(this, &id, inputs, cx);
                out.push(row("Inputs", stepper("flow-insp-inputs", *inputs, 2, 8, set, t, cx), t).into_any_element());
                out.push(note("Goes on once every input has a result.", t).into_any_element());
            }
            NodeKind::LoopUntil { condition, max_rounds } => {
                out.extend(self.condition_fields(id, condition, t, window, cx));
                let id = id.clone();
                let set = move |this: &mut Inspector, rounds: u8, cx: &mut Context<Inspector>| {
                    this.edit_node(
                        &id,
                        |kind| {
                            if let NodeKind::LoopUntil { max_rounds, .. } = kind {
                                *max_rounds = rounds;
                            }
                        },
                        cx,
                    )
                };
                out.push(row("Max rounds", stepper("flow-insp-rounds", *max_rounds, 1, 20, set, t, cx), t).into_any_element());
            }
            NodeKind::AskMeFirst { .. } => {
                out.push(section("Question", Some("you answer before it goes on".into()), self.area(Slot::Question, t, window, cx), t).into_any_element());
            }
            NodeKind::RunCommand { .. } => {
                out.push(section("Title", None, self.line(Slot::Title, false, t, window, cx), t).into_any_element());
                out.push(section("Command", None, self.line(Slot::Command, true, t, window, cx), t).into_any_element());
                out.push(row("Timeout (seconds)", self.number(Slot::Timeout, t, window, cx), t).into_any_element());
            }
            NodeKind::RunTests { .. } => {
                out.push(section("Title", None, self.line(Slot::Title, false, t, window, cx), t).into_any_element());
                out.push(section("Filter", Some("blank: every test".into()), self.line(Slot::TestFilter, true, t, window, cx), t).into_any_element());
            }
            NodeKind::Build { check_only, .. } => {
                out.push(section("Title", None, self.line(Slot::Title, false, t, window, cx), t).into_any_element());
                let id = id.clone();
                let toggle = switch(*check_only, t).id("flow-insp-check-only").cursor_pointer().on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.edit_node(
                            &id,
                            |kind| {
                                if let NodeKind::Build { check_only, .. } = kind {
                                    *check_only = !*check_only;
                                }
                            },
                            cx,
                        )
                    },
                ));
                out.push(row("Check only", toggle, t).into_any_element());
            }
            NodeKind::Commit { message, push } => out.extend(self.commit_form(id, message, *push, t, window, cx)),
            NodeKind::McpTool { server, tool, args, .. } => out.extend(self.mcp_tool_form(id, server, tool, args, t, window, cx)),
            NodeKind::OnPrompt => out.push(note("Runs when you send a message in a chat on this flow.", t).into_any_element()),
            NodeKind::OnPrComment { filter } => {
                let selected = match filter {
                    PrCommentFilter::Mentions => 0,
                    PrCommentFilter::Any => 1,
                    PrCommentFilter::Label { .. } => 2,
                };
                let items = || -> Vec<MenuItem> {
                    PR_FILTERS
                        .iter()
                        .enumerate()
                        .map(|(ix, name)| {
                            let id = id.clone();
                            MenuItem::new(*name, ix == selected, move |this, _, cx| {
                                this.edit_node(
                                    &id,
                                    |kind| {
                                        if let NodeKind::OnPrComment { filter } = kind {
                                            *filter = match (ix, &*filter) {
                                                (0, _) => PrCommentFilter::Mentions,
                                                (1, _) => PrCommentFilter::Any,
                                                (_, PrCommentFilter::Label { label }) => PrCommentFilter::Label { label: label.clone() },
                                                _ => PrCommentFilter::Label { label: String::new() },
                                            };
                                        }
                                    },
                                    cx,
                                )
                            })
                        })
                        .collect()
                };
                out.push(section("Comments", None, self.dropdown(Menu::PrFilter, PR_FILTERS[selected].into(), false, None, items, t, cx), t).into_any_element());
                if selected == 2 {
                    out.push(section("Label", None, self.line(Slot::PrLabel, false, t, window, cx), t).into_any_element());
                }
            }
            NodeKind::OnFileSave { .. } => {
                out.push(section("Pattern", None, self.line(Slot::Pattern, true, t, window, cx), t).into_any_element());
                out.push(row("Debounce (ms)", self.number(Slot::Debounce, t, window, cx), t).into_any_element());
            }
            NodeKind::OnSchedule { schedule } => {
                let selected = match schedule {
                    Schedule::EveryMinutes { .. } => 0,
                    Schedule::Daily { .. } => 1,
                    Schedule::Weekdays { .. } => 2,
                };
                let id = id.clone();
                let pick = move |this: &mut Inspector, ix: usize, cx: &mut Context<Inspector>| {
                    this.edit_node(
                        &id,
                        |kind| {
                            if let NodeKind::OnSchedule { schedule } = kind {
                                let at = match &*schedule {
                                    Schedule::Daily { at } | Schedule::Weekdays { at } => at.clone(),
                                    Schedule::EveryMinutes { .. } => "09:00".to_owned(),
                                };
                                *schedule = match ix {
                                    0 => Schedule::EveryMinutes { minutes: 60 },
                                    1 => Schedule::Daily { at },
                                    _ => Schedule::Weekdays { at },
                                };
                            }
                        },
                        cx,
                    )
                };
                out.push(
                    section("Runs", None, segmented("flow-insp-schedule", &["Every N min", "Daily at", "Weekdays at"], Some(selected), ROW_FIELD_H, pick, t, cx), t)
                        .into_any_element(),
                );
                let value_label = if selected == 0 { "Every (minutes)" } else { "At (HH:MM, local)" };
                out.push(row(value_label, self.number(Slot::ScheduleValue, t, window, cx), t).into_any_element());
            }
            NodeKind::Swarm { swarm } => {
                out.push(section("Name", None, self.line(Slot::SwarmName, false, t, window, cx), t).into_any_element());
                let members: Vec<String> = doc
                    .flow()
                    .swarms
                    .get(swarm)
                    .map(|swarm| {
                        swarm
                            .graph
                            .nodes
                            .iter()
                            .filter(|node| !matches!(node.kind, NodeKind::SwarmInput | NodeKind::SwarmOutput { .. }))
                            .map(|node| edit::node_name(doc.flow(), node))
                            .collect()
                    })
                    .unwrap_or_default();
                let id = id.clone();
                let hover = t.hover_bg;
                out.push(
                    h_flex()
                        .w_full()
                        .gap(px(10.))
                        .child(
                            h_flex()
                                .id("flow-insp-open-swarm")
                                .flex_none()
                                .h(px(ROW_FIELD_H))
                                .px(px(12.))
                                .gap(px(6.))
                                .rounded(px(8.))
                                .bg(t.flow.node_bg)
                                .border_1()
                                .border_color(t.border_strong)
                                .cursor_pointer()
                                .hover(move |style| style.bg(hover))
                                .text_size(px(TEXT))
                                .text_color(t.text)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.doc.update(cx, |doc, cx| doc.enter(&id, cx));
                                }))
                                .child("Open")
                                .child(Icon::new(IconName::ArrowRight).size(px(13.)).text_color(t.text_muted)),
                        )
                        .child(div().flex_1().min_w_0().text_size(px(SMALL)).text_color(t.text_muted).child(if members.is_empty() {
                            "Nothing inside yet".to_owned()
                        } else {
                            format!("Inside: {}", members.join(", "))
                        }))
                        .into_any_element(),
                );
            }
            NodeKind::SwarmInput => out.push(
                note("Where the swarm's work comes in: what is wired into the Swarm node's task arrives here, and runs what this hands it to.", t)
                    .into_any_element(),
            ),
            NodeKind::SwarmOutput { .. } => {
                out.push(section("Outputs", Some("comma-separated".into()), self.line(Slot::SwarmOutputs, true, t, window, cx), t).into_any_element());
                out.push(note("Each name is a results port on the Swarm node outside.", t).into_any_element());
            }
            NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::ReportToYou(_) => {}
        }
        out
    }

    fn condition_fields(&self, id: &NodeId, condition: &Condition, t: &Tokens, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let selected = condition_index(condition);
        let items = || -> Vec<MenuItem> {
            CONDITIONS
                .iter()
                .enumerate()
                .map(|(ix, name)| {
                    let id = id.clone();
                    MenuItem::new(*name, ix == selected, move |this, _, cx| {
                        this.edit_node(
                            &id,
                            |kind| {
                                if let NodeKind::Branch { condition } | NodeKind::LoopUntil { condition, .. } = kind
                                    && condition_index(condition) != ix
                                {
                                    *condition = new_condition(ix);
                                }
                            },
                            cx,
                        )
                    })
                })
                .collect()
        };
        let mut out =
            vec![section("Condition", None, self.dropdown(Menu::Condition, CONDITIONS[selected].into(), false, None, items, t, cx), t).into_any_element()];
        match condition {
            Condition::Passed => out.push(note("Yes when the step before it succeeded.", t).into_any_element()),
            Condition::Contains { .. } => {
                out.push(section("Text", Some("in the value it checks".into()), self.line(Slot::CondText, false, t, window, cx), t).into_any_element())
            }
            Condition::Field { .. } => {
                out.push(section("Field", Some("of a structured result".into()), self.line(Slot::CondPath, true, t, window, cx), t).into_any_element());
                out.push(section("Equals", None, self.line(Slot::CondEquals, true, t, window, cx), t).into_any_element());
            }
            Condition::Judge { .. } => out.push(
                section("Question", Some("the light model answers yes or no".into()), self.area(Slot::CondQuestion, t, window, cx), t).into_any_element(),
            ),
        }
        out
    }

    fn commit_form(&self, id: &NodeId, message: &CommitMessage, push: bool, t: &Tokens, window: &Window, cx: &Context<Self>) -> Vec<AnyElement> {
        let template = matches!(message, CommitMessage::Template { .. });
        let pick_id = id.clone();
        let pick = move |this: &mut Inspector, ix: usize, cx: &mut Context<Inspector>| {
            this.edit_node(
                &pick_id,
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
        };
        let mut message_field = v_flex()
            .w_full()
            .gap(px(8.))
            .child(segmented("flow-insp-commit", &["Written by @runner", "Template"], Some(usize::from(template)), ROW_FIELD_H, pick, t, cx));
        if template {
            message_field = message_field.child(self.area(Slot::CommitTemplate, t, window, cx));
        }
        let push_id = id.clone();
        let toggle = switch(push, t).id("flow-insp-push").cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.edit_node(
                &push_id,
                |kind| {
                    if let NodeKind::Commit { push, .. } = kind {
                        *push = !*push;
                    }
                },
                cx,
            )
        }));
        vec![section("Message", None, message_field, t).into_any_element(), row("Push", toggle, t).into_any_element()]
    }

    #[allow(clippy::too_many_arguments)]
    fn mcp_tool_form(
        &self,
        id: &NodeId,
        server: &str,
        tool: &str,
        args: &Map<String, Json>,
        t: &Tokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let status = || match &self.mcp {
            Mcp::Idle | Mcp::Loading => Some(MenuItem::disabled("Loading your MCP servers…")),
            Mcp::Failed(err) => Some(MenuItem::disabled(err.clone())),
            Mcp::Ready(servers) if servers.is_empty() => Some(MenuItem::disabled("No MCP servers set up")),
            Mcp::Ready(_) => None,
        };
        let servers = || {
            let mut names: Vec<String> = self.mcp.servers().iter().map(|known| known.server.clone()).collect();
            if !server.is_empty() && !names.iter().any(|name| name == server) {
                names.push(server.to_owned());
            }
            let mut items: Vec<MenuItem> = status().into_iter().collect();
            items.extend(names.into_iter().map(|name| {
                let id = id.clone();
                let selected = name == server;
                MenuItem::new(name.clone(), selected, move |this, _, cx| {
                    let name = name.clone();
                    this.edit_node(
                        &id,
                        |kind| {
                            if let NodeKind::McpTool { server, tool, .. } = kind
                                && *server != name
                            {
                                *server = name;
                                tool.clear();
                            }
                        },
                        cx,
                    )
                })
            }));
            items
        };
        let tools = || {
            if server.is_empty() {
                return vec![MenuItem::disabled("Choose a server first")];
            }
            let mut names: Vec<String> = self.mcp.tools(server).iter().map(|known| known.name.clone()).collect();
            if !tool.is_empty() && !names.iter().any(|name| name == tool) {
                names.push(tool.to_owned());
            }
            let mut items: Vec<MenuItem> = status().into_iter().collect();
            items.extend(names.into_iter().map(|name| {
                let id = id.clone();
                let selected = name == tool;
                MenuItem::new(name.clone(), selected, move |this, _, cx| {
                    let name = name.clone();
                    this.edit_node(
                        &id,
                        |kind| {
                            if let NodeKind::McpTool { tool, .. } = kind {
                                *tool = name;
                            }
                        },
                        cx,
                    )
                })
                .mono()
            }));
            items
        };
        let server_label: SharedString = if server.is_empty() { "Choose a server".into() } else { server.to_owned().into() };
        let tool_label: SharedString = if tool.is_empty() { "Choose a tool".into() } else { tool.to_owned().into() };
        let description = self.mcp.tool(server, tool).map(|info| info.description.clone()).filter(|text| !text.is_empty());
        let mut out = vec![
            section("Title", None, self.line(Slot::Title, false, t, window, cx), t).into_any_element(),
            section("Server", None, self.dropdown(Menu::McpServer, server_label, false, None, servers, t, cx), t).into_any_element(),
            section("Tool", None, self.dropdown(Menu::McpTool, tool_label, true, None, tools, t, cx), t).into_any_element(),
        ];
        if let Some(description) = description {
            out.push(note(description, t).into_any_element());
        }
        out.push(section("Arguments", Some("text can use {summary}".into()), self.arg_rows(id, tool, args, t, window, cx), t).into_any_element());
        out
    }

    /// `key = value` per argument; ones the schema doesn't name can go.
    fn arg_rows(&self, id: &NodeId, tool: &str, args: &Map<String, Json>, t: &Tokens, window: &Window, cx: &Context<Self>) -> Div {
        let schema: Vec<String> = match self.doc.read(cx).node(id).map(|node| &node.kind) {
            Some(NodeKind::McpTool { server, .. }) => schema_props(self.mcp.tool(server, tool)).into_iter().map(|(key, _)| key).collect(),
            _ => Vec::new(),
        };
        let hover = t.hover_bg;
        let rows = self.arg_keys.iter().zip(&self.arg_inputs).enumerate().map(|(ix, (key, state))| {
            let focused = state.read(cx).focus_handle(cx).is_focused(window);
            let extra = !schema.contains(key) && args.contains_key(key);
            let id = id.clone();
            let remove_key = key.clone();
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    div()
                        .flex_none()
                        .w(px(92.))
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(SMALL))
                        .text_color(t.text_secondary)
                        .child(key.clone()),
                )
                .child(div().flex_none().text_size(px(SMALL)).text_color(faint(t)).child("="))
                .child(
                    field_box(ROW_FIELD_H, focused, t).flex_1().min_w_0().child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(t.mono_font.clone())
                            .child(Input::new(state).appearance(false).px_0().py_0().text_size(px(SMALL))),
                    ),
                )
                .when(extra, |row| {
                    row.child(
                        div()
                            .id(("flow-insp-arg-remove", ix))
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.edit_node(
                                    &id,
                                    |kind| {
                                        if let NodeKind::McpTool { args, .. } = kind {
                                            args.remove(&remove_key);
                                        }
                                    },
                                    cx,
                                )
                            }))
                            .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted)),
                    )
                })
        });
        let focused = self.new_arg.read(cx).focus_handle(cx).is_focused(window);
        v_flex().w_full().gap(px(6.)).children(rows).child(
            field_box(ROW_FIELD_H, focused, t)
                .w_full()
                .child(Icon::new(IconName::Plus).size(px(13.)).text_color(faint(t)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(t.mono_font.clone())
                        .child(Input::new(&self.new_arg).appearance(false).px_0().py_0().text_size(px(SMALL))),
                ),
        )
    }

    fn render_wire(&self, doc: &FlowDoc, wire: &Wire, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let color = wire_color(wire.kind, t);
        let icon = match wire.kind {
            WireKind::RunsNext => IconName::ArrowRight,
            WireKind::HandsWorkTo => IconName::Send,
            WireKind::Results => IconName::CornerDownRight,
            WireKind::CanTalk => IconName::MessageCircle,
        };
        let mut items = vec![
            self.header(tile(icon, TILE, color.opacity(0.16), color).into_any_element(), wire_word(wire.kind).into(), "Wire".into(), true, t, cx)
                .into_any_element(),
        ];
        let problems = doc.wire_problems(&wire.id);
        if !problems.is_empty() {
            items.push(problem_lines(&problems, t).into_any_element());
        }
        let end = |ix: usize, word: &'static str, end: &dove_flow::model::PortRef| {
            let node = doc.node(&end.node);
            let name = node.map_or_else(|| end.node.to_string(), |node| edit::node_name(doc.flow(), node));
            let port = node
                .and_then(|node| ports::ports(&node.kind, &doc.flow().swarms).into_iter().find(|port| port.id == end.port))
                .map_or_else(|| end.port.to_string(), |port| port.label);
            let other = end.node.clone();
            let accent = t.accent;
            h_flex()
                .w_full()
                .min_h(px(24.))
                .gap(px(8.))
                .child(div().flex_none().w(px(40.)).text_size(px(TEXT)).text_color(t.text_muted).child(word))
                .child(
                    div()
                        .id(("flow-insp-wire-end", ix))
                        .flex_none()
                        .text_size(px(TEXT))
                        .text_color(t.text)
                        .cursor_pointer()
                        .hover(move |style| style.text_color(accent))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(&other, cx)))
                        .child(name),
                )
                .child(div().flex_1().min_w_0().truncate().font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_muted).child(port))
        };
        items.push(
            v_flex()
                .w_full()
                .child(h_flex().gap(px(8.)).mb(px(6.)).child(div().w(px(18.)).h(px(2.)).rounded_full().bg(color)).child(label(
                    match wire.kind {
                        WireKind::RunsNext => "runs next",
                        WireKind::HandsWorkTo => "hands work to",
                        WireKind::Results => "results",
                        WireKind::CanTalk => "can talk",
                    },
                    t,
                )))
                .child(end(0, "From", &wire.from))
                .child(end(1, "To", &wire.to))
                .into_any_element(),
        );
        let into_agent_start =
            wire.kind == WireKind::RunsNext && wire.to.port.as_str() == "start" && doc.node(&wire.to.node).is_some_and(|node| node.kind.agent().is_some());
        if into_agent_start {
            let on = wire.retry.is_some();
            let toggle_id = wire.id.clone();
            let step_id = wire.id.clone();
            let toggle = switch(on, t).id("flow-insp-retry").cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.doc.update(cx, |doc, cx| doc.set_retry(&toggle_id, if on { None } else { Some(3) }, cx));
            }));
            items.push(
                h_flex()
                    .w_full()
                    .min_h(px(ROW_FIELD_H))
                    .gap(px(10.))
                    .child(div().flex_1().text_size(px(TEXT)).text_color(t.text).child(if on { "Retry up to" } else { "Retry when it fails" }))
                    .when_some(wire.retry, |row, retry| {
                        row.child(stepper(
                            "flow-insp-retries",
                            retry,
                            1,
                            10,
                            move |this, retry, cx| {
                                this.doc.update(cx, |doc, cx| doc.set_retry(&step_id, Some(retry), cx));
                            },
                            t,
                            cx,
                        ))
                    })
                    .child(toggle)
                    .into_any_element(),
            );
        }
        let danger = t.danger;
        let hover = t.hover_bg;
        items.push(
            h_flex()
                .id("flow-insp-delete-wire")
                .flex_none()
                .h(px(ROW_FIELD_H))
                .px(px(12.))
                .gap(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .text_size(px(TEXT))
                .text_color(danger)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.doc.update(cx, |doc, cx| doc.delete_selection(cx))))
                .child(Icon::new(IconName::Trash).size(px(14.)).text_color(danger))
                .child("Delete wire")
                .into_any_element(),
        );
        Self::body(items)
    }

    fn render_many(&self, selection: &Selection, t: &Tokens, cx: &Context<Self>) -> AnyElement {
        let count = selection.nodes.len() + selection.wires.len();
        let what = match (selection.nodes.len(), selection.wires.len()) {
            (nodes, 0) => format!("{nodes} nodes"),
            (0, wires) => format!("{wires} wires"),
            _ => format!("{count} items"),
        };
        let tile = tile(IconName::Users, TILE, t.flow.head_agent, t.flow.delegate).into_any_element();
        Self::body(vec![
            self.header(tile, what.into(), "Selected".into(), true, t, cx).into_any_element(),
            note(concat!(crate::actions::secondary_name!(), "+G makes a swarm of the selected nodes; Delete removes them."), t).into_any_element(),
        ])
    }

    fn render_flow(&self, doc: &FlowDoc, t: &Tokens, window: &Window, cx: &Context<Self>) -> AnyElement {
        let talk = doc.flow().talk;
        let problems: Vec<&Problem> = doc.problems().collect();
        let tile = tile(IconName::Workflow, TILE, t.flow.head_agent, t.flow.delegate).into_any_element();
        let pick = |this: &mut Inspector, ix: usize, cx: &mut Context<Inspector>| {
            let talk = if ix == 0 { TalkMode::Wired } else { TalkMode::Open };
            this.doc.update(cx, |doc, cx| doc.update_meta(None, |meta| meta.talk = talk, cx));
        };
        let talk_note = match talk {
            TalkMode::Wired => "Wired: parents and children, plus can-talk wires.",
            TalkMode::Open => "Open: anyone in the run can message anyone, as the built-in Flock.",
        };
        let problem_list: AnyElement = if problems.is_empty() {
            note("No problems.", t).into_any_element()
        } else {
            problem_lines(&problems, t).into_any_element()
        };
        Self::body(vec![
            self.header(tile, "Flow".into(), "Settings for every run of this flow".into(), false, t, cx).into_any_element(),
            section("Name", None, self.line(Slot::FlowName, false, t, window, cx), t).into_any_element(),
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(label("Limits", t).mb(px(1.)))
                .child(row("Budget per run", self.number(Slot::FlowBudget, t, window, cx), t))
                .child(row("Max agents at once", self.number(Slot::MaxAgents, t, window, cx), t))
                .child(row("Max nesting depth", self.number(Slot::MaxDepth, t, window, cx), t))
                .into_any_element(),
            section(
                "Messaging",
                None,
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(segmented(
                        "flow-insp-talk",
                        &["Wired", "Open"],
                        Some(usize::from(talk == TalkMode::Open)),
                        ROW_FIELD_H,
                        pick,
                        t,
                        cx,
                    ))
                    .child(note(talk_note, t)),
                t,
            )
            .into_any_element(),
            {
                let refs = doc.flow().guards.clone();
                section(
                    "Guards",
                    Some("every agent of the flow".into()),
                    self.guards_field(
                        Menu::FlowGuards,
                        &refs,
                        |this, refs, cx| this.doc.update(cx, |doc, cx| doc.update_meta(None, |meta| meta.guards = refs, cx)),
                        t,
                        cx,
                    ),
                    t,
                )
                .into_any_element()
            },
            section("Problems", None, problem_list, t).into_any_element(),
        ])
    }

    fn render_content(&self, t: &Tokens, window: &Window, cx: &Context<Self>) -> AnyElement {
        let doc = self.doc.read(cx);
        let selection = doc.selection();
        if let Some(id) = selection.single_node()
            && let Some(node) = doc.node(id)
        {
            return self.render_node(doc, node, t, window, cx);
        }
        if let Some(id) = selection.single_wire()
            && let Some(wire) = doc.wire(id)
        {
            return self.render_wire(doc, wire, t, cx);
        }
        if !selection.is_empty() {
            return self.render_many(selection, t, cx);
        }
        self.render_flow(doc, t, window, cx)
    }

    /// The tools or Report to you sheet (flock-flow-tools.png): a card
    /// floating over the canvas, its right edge against the inspector's left.
    fn render_sheet(&self, t: &Tokens, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let doc = self.doc.read(cx);
        let (frame_id, content) = if let Some(sheet) = &self.tools
            && let Some(node) = doc.node(&sheet.node)
            && let Some(agent) = node.kind.agent()
        {
            let name = edit::node_name(doc.flow(), node);
            ("flow-tools-sheet-frame", tools_sheet::render(self, sheet, agent, &name, t, window, cx))
        } else if self.report_open
            && let Some(id) = doc.selection().single_node()
            && let Some(node) = doc.node(id)
            && let NodeKind::ReportToYou(report) = &node.kind
        {
            ("flow-report-sheet-frame", report_sheet::render(self, id, report, t, window, cx))
        } else {
            return None;
        };
        let focus = self.focus.clone();
        Some(
            v_flex()
                .id(frame_id)
                .absolute()
                .top(px(SHEET_MARGIN))
                .bottom(px(SHEET_MARGIN))
                .right(px(INSPECTOR_W + SHEET_MARGIN))
                .w(px(SHEET_W))
                .rounded(px(SHEET_RADIUS))
                .bg(t.flow.chrome_bg)
                .border_1()
                .border_color(t.border_strong)
                .shadow(t.popover_shadows())
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    if !focus.contains_focused(window, cx) {
                        focus.focus(window, cx);
                    }
                })
                // A click outside closes it, unless it lands in one of its menus.
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if this.menu.is_some() || this.picker.is_some() || (this.tools.is_none() && !this.report_open) {
                        return;
                    }
                    this.tools = None;
                    this.report_open = false;
                    this.adding_destination = false;
                    cx.notify();
                }))
                .child(content)
                .into_any_element(),
        )
    }

    /// A Report node in the column: where its result goes, and the sheet's button.
    fn report_summary(&self, report: &ReportNode, t: &Tokens, cx: &Context<Self>) -> Vec<AnyElement> {
        let line = |icon: IconName, name: String, state: String| {
            h_flex()
                .w_full()
                .min_h(px(24.))
                .gap(px(8.))
                .child(Icon::new(icon).size(px(13.)).text_color(t.text_muted))
                .child(div().flex_1().min_w_0().truncate().text_size(px(TEXT)).text_color(t.text).child(name))
                .child(div().flex_none().text_size(px(SMALL)).text_color(t.text_muted).child(state))
        };
        let mut places = v_flex().w_full().child(label("Where the result goes", t).mb(px(4.))).child(line(
            IconName::MessageSquare,
            "Chat".to_owned(),
            "always".to_owned(),
        ));
        for dest in &report.destinations {
            let icon = if dest.server.to_lowercase().contains("github") { IconName::Github } else { IconName::Plug };
            let state = match (dest.enabled, report_sheet::when_text(dest.when)) {
                (false, _) => "off".to_owned(),
                (true, Some(when)) => when.to_owned(),
                (true, None) => "on".to_owned(),
            };
            places = places.child(line(icon, format!("{} · {}", geometry::title_case(&dest.server), dest.tool), state));
        }
        let when = match report.when {
            ReportWhen::Always => "Always",
            ReportWhen::OnFailure => "Only on failure",
            ReportWhen::OnSuccess => "Only on success",
        };
        let hover = t.hover_bg;
        vec![
            places.into_any_element(),
            row("When to report", div().text_size(px(TEXT)).text_color(t.text_muted).child(when), t).into_any_element(),
            h_flex()
                .id("flow-insp-open-report")
                .flex_none()
                .h(px(ROW_FIELD_H))
                .px(px(12.))
                .gap(px(6.))
                .rounded(px(8.))
                .bg(t.flow.node_bg)
                .border_1()
                .border_color(t.border_strong)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .text_size(px(TEXT))
                .text_color(t.text)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.report_open = true;
                    cx.notify();
                }))
                .child(Icon::new(IconName::ArrowLeft).size(px(13.)).text_color(t.text_muted))
                .child("Edit Report to you")
                .into_any_element(),
        ]
    }
}

impl Render for Inspector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let needs_mcp = self.tools.is_some() || {
            let doc = self.doc.read(cx);
            doc.selection()
                .single_node()
                .and_then(|id| doc.node(id))
                .is_some_and(|node| matches!(node.kind, NodeKind::ReportToYou(_) | NodeKind::McpTool { .. }))
        };
        if needs_mcp {
            self.ensure_mcp(window, cx);
        }
        let t = tokens(cx);
        self.targets.borrow_mut().clear();
        let focus = self.focus.clone();
        v_flex()
            .relative()
            .id("flow-inspector")
            .track_focus(&self.focus)
            .flex_none()
            .w(px(INSPECTOR_W))
            .h_full()
            .bg(t.flow.chrome_bg)
            .border_l_1()
            .border_color(t.border)
            // A click on the column (not a field) takes the keyboard from the
            // canvas, so Esc closes what is open here.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !focus.contains_focused(window, cx) {
                    focus.focus(window, cx);
                }
            })
            .child(self.render_content(&t, window, cx))
            .children(self.render_sheet(&t, window, cx))
            .children(self.picker.as_ref().map(|(picker, _)| picker.clone()))
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn agent() -> NodeKind {
        NodeKind::Agent(AgentNode { role: "IDA Agent".into(), ..AgentNode::default() })
    }

    #[test]
    fn money_round_trips_and_blank_is_none() {
        assert_eq!(money(Some(5.)), "$5.00");
        assert_eq!(money(None), "");
        assert_eq!(parse_money("$5"), Some(Some(5.)));
        assert_eq!(parse_money(" 2.5 "), Some(Some(2.5)));
        assert_eq!(parse_money(""), Some(None));
        assert_eq!(parse_money("$"), Some(None));
        assert_eq!(parse_money("five"), None);
        assert_eq!(parse_money("-1"), None);
    }

    #[test]
    fn a_field_typed_into_keeps_text_that_means_the_same() {
        let mut kind = agent();
        put_node(Slot::Budget, "$5.0", &mut kind);
        let snap = Snapshot { node: Some((NodeId::new("n1"), kind.clone())), meta: FlowMeta::of(&dove_flow::default_flow(&[], false)), swarm: None };
        assert_eq!(snap.text(Slot::Budget).as_deref(), Some("$5.00"));
        assert!(snap.agrees(Slot::Budget, "$5.0"), "still $5: left alone while typing");
        assert!(snap.agrees(Slot::Budget, "5"));
        assert!(!snap.agrees(Slot::Budget, "$6"), "an undo to another amount resets it");
        // Not a number: nothing stored, so nothing to reset while typing.
        assert!(snap.agrees(Slot::Copies, "abc"));
        assert!(snap.agrees(Slot::Copies, "1 "));
    }

    #[test]
    fn copies_clamp_and_outputs_split() {
        let mut kind = agent();
        put_node(Slot::Copies, "100", &mut kind);
        assert_eq!(kind.agent().unwrap().limits.copies, 64);
        put_node(Slot::Copies, "0", &mut kind);
        assert_eq!(kind.agent().unwrap().limits.copies, 1);
        let mut output = NodeKind::SwarmOutput { outputs: Vec::new() };
        put_node(Slot::SwarmOutputs, "findings, , notes ", &mut output);
        assert_eq!(node_text(Slot::SwarmOutputs, &output).as_deref(), Some("findings, notes"));
    }

    #[test]
    fn selectors_keep_their_effort_suffix() {
        assert_eq!(strip_effort("anthropic/claude-opus-5-5:high"), "anthropic/claude-opus-5-5");
        assert_eq!(strip_effort("ollama/qwen3:8b"), "ollama/qwen3:8b");
        assert_eq!(with_suffix("anthropic/claude-opus-5-5:high", "openai/gpt-6"), "openai/gpt-6:high");
        assert_eq!(with_suffix("", "@worker"), "@worker");
    }

    #[test]
    fn json_fields_store_numbers_and_strings() {
        assert_eq!(json_value("3", None), Json::from(3));
        assert_eq!(json_value("3", Some("string")), Json::String("3".into()));
        assert_eq!(json_value("{summary}", None), Json::String("{summary}".into()));
        assert_eq!(json_text(&Json::String("#eng".into())), "#eng");
    }

    fn wire(id: &str, from: (&str, &str), to: (&str, &str)) -> Wire {
        let end = |(node, port): (&str, &str)| dove_flow::model::PortRef { node: NodeId::new(node), port: PortId::new(port) };
        Wire { id: dove_flow::model::WireId::new(id), kind: WireKind::HandsWorkTo, from: end(from), to: end(to), retry: None }
    }

    /// A Parallel `p` with three lanes, each wired to an agent.
    fn parallel(wires: Vec<Wire>) -> Flow {
        let node = |id: &str, kind: NodeKind| Node { id: NodeId::new(id), at: [0., 0.], kind };
        let mut flow = dove_flow::default_flow(&[], false);
        flow.graph = dove_flow::model::Graph {
            nodes: vec![node("p", NodeKind::Parallel { lanes: 3 }), node("x", agent()), node("y", agent()), node("z", agent())],
            wires,
        };
        flow
    }

    fn lanes_after(flow: &Flow, count: u8) -> (Flow, Edit) {
        let edit = port_count_edit(flow, &[], &NodeId::new("p"), count).unwrap();
        let mut after = flow.clone();
        edit.apply(&mut after);
        (after, edit)
    }

    #[test]
    fn fewer_lanes_take_their_wires_out_in_one_undoable_edit() {
        let flow = parallel(vec![wire("w1", ("p", "a"), ("x", "task")), wire("w2", ("p", "b"), ("y", "task")), wire("w3", ("p", "c"), ("z", "task"))]);
        let (after, edit) = lanes_after(&flow, 2);
        assert_eq!(after.graph.node(&NodeId::new("p")).unwrap().kind, NodeKind::Parallel { lanes: 2 });
        assert_eq!(after.graph.wires.iter().map(|wire| wire.id.as_str()).collect::<Vec<_>>(), ["w1", "w2"], "`b` is wired: `c`'s wire goes");
        let mut undone = after.clone();
        edit.inverse().apply(&mut undone);
        assert_eq!(undone, flow, "undo puts the lane and its wire back");
    }

    #[test]
    fn a_wire_on_a_gone_port_moves_to_the_last_port_left_when_it_is_free() {
        let flow = parallel(vec![wire("w1", ("p", "a"), ("x", "task")), wire("w3", ("p", "c"), ("z", "task"))]);
        let (after, edit) = lanes_after(&flow, 2);
        let moved = after.graph.wire(&dove_flow::model::WireId::new("w3")).unwrap();
        assert_eq!(moved.from.port.as_str(), "b");
        let mut undone = after.clone();
        edit.inverse().apply(&mut undone);
        assert_eq!(undone, flow);
        // More lanes is only the count.
        assert!(matches!(port_count_edit(&flow, &[], &NodeId::new("p"), 4), Some(Edit::SetNode { .. })));
    }
}
