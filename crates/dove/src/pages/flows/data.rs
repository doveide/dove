//! What the Flows page shows of each flow, and the words for it: the
//! user's flows ("Just me", `<agent dir>/flows`) and the project's
//! (`.dove/flows/*.json`, shared through git), read off the UI thread with
//! how often each ran and what a run cost ([`dove_flow::runs::usage`]); the
//! card's line ("a lead and 3 roles · about $0.60 a run"), its icon, the
//! model each agent runs on, and what keeps a flow from running here ("Mistral
//! isn't connected").

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_flow::{
    BUILTIN_ID, Flow, FlowId,
    model::{AgentNode, McpGrants, Node, NodeKind},
    project,
    store::{FlowStore, Index, project_key},
};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use crate::{
    tasks::ModelChoice,
    theme::{Tokens, with_alpha},
};

/// Where a flow lives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FlowRef {
    /// The built-in Default team (no file).
    Builtin,
    /// "Just me": `<agent dir>/flows/<id>.dove-flow`.
    User(FlowId),
    /// "This project": `<root>/.dove/flows/<slug>.json`.
    Project(PathBuf),
}

impl FlowRef {
    /// How the index names it (a project's mapping, the default).
    pub fn index_id(&self) -> FlowId {
        match self {
            FlowRef::Builtin => FlowId::new(BUILTIN_ID),
            FlowRef::User(id) => id.clone(),
            FlowRef::Project(path) => project::reference(path),
        }
    }

    /// Whether it can be what every project's new tasks start on: not a
    /// project's own flow, which only that project's `.dove/flows` holds
    /// (every other project's tasks would fall back to the default).
    pub fn for_every_project(&self) -> bool {
        !matches!(self, FlowRef::Project(_))
    }
}

/// One flow as the page lists it.
#[derive(Clone, Debug)]
pub struct Entry {
    pub at: FlowRef,
    pub name: String,
    /// `None`: its file doesn't open (`error` says why).
    pub flow: Option<Arc<Flow>>,
    pub error: Option<String>,
    /// A project flow git left with conflict markers: `flow` is your side,
    /// and opening it opens the merge.
    pub conflicted: bool,
    /// Runs kept (90 days) and what an ended one cost on average.
    pub runs: usize,
    pub average: Option<f64>,
}

/// Everything the page reads off the UI thread.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    pub entries: Vec<Entry>,
    pub index: Index,
    pub project_key: Option<String>,
}

impl Loaded {
    /// The flow new tasks in this project run on (its mapping, else the
    /// default, else the built-in).
    pub fn used_for_new_tasks(&self) -> FlowId {
        let mapped = self.project_key.as_ref().and_then(|key| self.index.projects.get(key));
        mapped.or(self.index.default.as_ref()).cloned().unwrap_or_else(|| FlowId::new(BUILTIN_ID))
    }
}

/// Reads the flows (blocking: call it off the UI thread). `builtin` is the
/// Default team as the runtime builds it.
pub fn load(agent_dir: Option<&Path>, root: Option<&Path>, builtin: Flow) -> Loaded {
    let now = i64::try_from(dove_flow::saves::now_ms()).unwrap_or(i64::MAX);
    let usage = |id: &FlowId| agent_dir.map_or((0, None), |dir| dove_flow::runs::usage(dir, id, now));
    let mut entries = Vec::new();
    let (runs, average) = usage(&FlowId::new(BUILTIN_ID));
    entries.push(Entry {
        at: FlowRef::Builtin,
        name: DEFAULT_TEAM.into(),
        flow: Some(Arc::new(builtin)),
        error: None,
        conflicted: false,
        runs,
        average,
    });
    if let Some(root) = root {
        for (path, flow) in project::list(root) {
            let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            let (runs, average) = flow.as_ref().map_or((0, None), |flow| usage(&flow.id));
            entries.push(match flow {
                Ok(flow) => Entry {
                    at: FlowRef::Project(path),
                    name: flow.name.clone(),
                    flow: Some(Arc::new(flow)),
                    error: None,
                    conflicted: false,
                    runs,
                    average,
                },
                Err(error) => match yours_side(root, &path) {
                    // Both sides changed it: show yours, its card opens the merge.
                    Some(flow) => Entry {
                        at: FlowRef::Project(path),
                        name: flow.name.clone(),
                        flow: Some(Arc::new(flow)),
                        error: None,
                        conflicted: true,
                        runs,
                        average,
                    },
                    None => Entry {
                        at: FlowRef::Project(path),
                        name: stem,
                        flow: None,
                        error: Some(error.to_string()),
                        conflicted: false,
                        runs,
                        average,
                    },
                },
            });
        }
    }
    let mut index = Index::default();
    if let Some(dir) = agent_dir {
        let store = FlowStore::open(dir);
        for summary in store.list() {
            let (runs, average) = usage(&summary.id);
            let flow = store.load(&summary.id);
            entries.push(Entry {
                at: FlowRef::User(summary.id),
                name: summary.name,
                error: flow.as_ref().err().map(ToString::to_string),
                flow: flow.ok().map(Arc::new),
                conflicted: false,
                runs,
                average,
            });
        }
        index = store.index();
    }
    Loaded { entries, index, project_key: root.map(project_key) }
}

/// Your side of a project flow git left with conflict markers (`None` when
/// it has none, or git doesn't have that side).
fn yours_side(root: &Path, path: &Path) -> Option<Flow> {
    let text = std::fs::read_to_string(path).ok()?;
    if !dove_flow::merge::has_conflict_markers(&text) {
        return None;
    }
    let root = super::git::toplevel(path).unwrap_or_else(|| root.to_path_buf());
    let yours = super::git::show(&root, ":2", &super::git::relative(&root, path))?;
    dove_flow::parse(&yours).ok()
}

/// The built-in flow's name.
pub const DEFAULT_TEAM: &str = "Default team";

/// What the card says the Default team does.
pub const DEFAULT_TEAM_SUMMARY: &str = "Dove plans the task and hands parts to Worker, Reviewer and Tester.";

// The models.

/// What the page knows of models: the connected ones, the catalog's others,
/// what each role runs on, provider names.
#[derive(Clone, Debug, Default)]
pub struct Models {
    pub connected: Vec<ModelChoice>,
    pub unconnected: Vec<ModelChoice>,
    /// `(role, provider/id)`.
    pub roles: Vec<(String, Arc<str>)>,
    /// `(provider id, name)`.
    pub providers: Vec<(String, String)>,
}

impl Models {
    pub fn read(cx: &mut App) -> Self {
        let roles = ["lead", "worker", "reviewer", "runner"]
            .iter()
            .filter_map(|role| crate::ai::models::role_model(role, cx).map(|model| ((*role).to_owned(), model)))
            .collect();
        Self {
            connected: crate::tasks::model_choices(cx),
            unconnected: crate::tasks::unconnected_models(cx),
            roles,
            providers: crate::ai::ui::provider_names(),
        }
    }

    /// The `provider/id` a selector runs on here (`@worker` → the role's).
    pub fn resolve(&self, selector: &str) -> Option<Arc<str>> {
        let selector = selector.split(':').next().unwrap_or(selector).trim();
        match selector.strip_prefix('@') {
            Some(role) => self.roles.iter().find(|(name, _)| name == role).map(|(_, model)| model.clone()),
            None if selector.is_empty() => self.roles.iter().find(|(name, _)| name == "lead").map(|(_, model)| model.clone()),
            None => Some(selector.into()),
        }
    }

    fn choice(&self, id: &str) -> Option<&ModelChoice> {
        self.connected.iter().chain(&self.unconnected).find(|choice| &*choice.id == id)
    }

    /// "Opus 5.5": a model selector as cards and thumbnails name it.
    pub fn name(&self, selector: &str) -> String {
        match self.resolve(selector) {
            Some(id) => match self.choice(&id) {
                Some(choice) => crate::panes::agents_panel::model_menu::short_name(&choice.name).to_owned(),
                None => dove_flow::diff::model_label(&id),
            },
            None => dove_flow::diff::model_label(selector),
        }
    }

    /// The provider's name ("Mistral").
    pub fn provider_name(&self, provider: &str) -> String {
        crate::ai::ui::name_of(&self.providers, provider)
    }

    /// Whether `selector` runs here: its role has a model, or its provider
    /// is connected.
    pub fn runs(&self, selector: &str) -> bool {
        let Some(id) = self.resolve(selector) else { return false };
        let provider = provider_of(&id);
        self.connected.iter().any(|choice| *choice.id == *id || &*choice.provider == provider)
    }
}

pub fn provider_of(id: &str) -> &str {
    id.split_once('/').map_or("", |(provider, _)| provider)
}

/// The agents of a flow (swarms' included).
pub fn agents(flow: &Flow) -> impl Iterator<Item = &AgentNode> {
    std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .flat_map(|graph| &graph.nodes)
        .filter_map(|node| node.kind.agent())
}

/// Why `flow` can't run here, as the card's red line says it: "Mistral
/// isn't connected" (the first agent whose model's provider isn't).
pub fn blocker(flow: &Flow, models: &Models) -> Option<String> {
    let agent = agents(flow).find(|agent| !models.runs(&agent.model))?;
    let id = models.resolve(&agent.model)?;
    let provider = provider_of(&id);
    let name = if provider.is_empty() { models.name(&agent.model) } else { models.provider_name(provider) };
    Some(format!("{name} isn't connected"))
}

// The card's words.

/// How many copies of `node` a card counts and its thumbnail draws. The
/// Default team's roles may run up to 32 copies each, as many as its lead
/// asks for; that is a cap, not what a run takes, so they count once.
pub fn copies(flow: &Flow, node: &Node) -> u16 {
    match node.kind.agent() {
        Some(_) if flow.id.as_str() == BUILTIN_ID => 1,
        Some(agent) => agent.limits.copies.max(1),
        None => 1,
    }
}

/// "$0.60": to the nearest five cents, at least $0.05.
pub fn money(usd: f64) -> String {
    let rounded = ((usd * 20.).round() / 20.).max(0.05);
    format!("${rounded:.2}")
}

/// "About $0.20 to $0.60 a run": a template's range before it ever ran.
pub fn range(usd: f64) -> String {
    format!("About {} to {} a run", money(usd * 0.5), money(usd * 1.5))
}

/// The card's line before the cost: how it starts or what's in it, and
/// what it uses ("3 steps · 3 providers", "a lead and 3 roles",
/// "starts on a PR comment", "5 steps · uses IDA").
pub fn shape(flow: &Flow, models: &Models) -> String {
    let nodes = &flow.graph.nodes;
    let trigger = nodes.iter().find_map(|node| match &node.kind {
        NodeKind::OnPrComment { .. } => Some("starts on a PR comment"),
        NodeKind::OnPullRequest { .. } => Some("starts when a PR opens"),
        NodeKind::OnMerge { .. } => Some("starts after a merge"),
        NodeKind::OnIssue { .. } => Some("starts on a new issue"),
        NodeKind::OnSchedule { .. } => Some("starts on a schedule"),
        NodeKind::OnFileSave { .. } => Some("starts when a file is saved"),
        _ => None,
    });
    let mut parts: Vec<String> = Vec::new();
    if let Some(trigger) = trigger {
        parts.push(trigger.into());
    } else if let Some(roles) = lead_and_roles(flow) {
        parts.push(roles);
    } else {
        let steps = nodes.iter().filter(|node| is_step(&node.kind)).count();
        parts.push(format!("{steps} {}", if steps == 1 { "step" } else { "steps" }));
    }
    if trigger.is_none() {
        let servers: BTreeSet<String> = agents(flow)
            .flat_map(|agent| match &agent.tools.mcp {
                McpGrants::Some(map) => map.keys().cloned().collect::<Vec<_>>(),
                McpGrants::All => Vec::new(),
            })
            .chain(nodes.iter().filter_map(|node| match &node.kind {
                NodeKind::McpTool { server, .. } => Some(server.clone()),
                _ => None,
            }))
            .collect();
        let resolved: BTreeSet<String> = agents(flow).filter_map(|agent| models.resolve(&agent.model).map(|id| id.to_string())).collect();
        let providers: BTreeSet<&str> = resolved.iter().map(|id| provider_of(id)).collect();
        if let Some(server) = servers.iter().next() {
            parts.push(format!("uses {}", dove_agent::mcp::server_title(server)));
        } else if providers.len() > 2 {
            parts.push(format!("{} providers", providers.len()));
        } else if resolved.len() > 1 {
            parts.push(format!("{} models", resolved.len()));
        }
    }
    parts.join(" · ")
}

/// A node that does a piece of the work (not a trigger, a fork or the report).
fn is_step(kind: &NodeKind) -> bool {
    !kind.is_trigger()
        && !matches!(
            kind,
            NodeKind::ReportToYou(_)
                | NodeKind::Parallel { .. }
                | NodeKind::WaitForAll { .. }
                | NodeKind::SwarmInput
                | NodeKind::SwarmOutput { .. }
        )
}

/// "a lead and 3 roles": a lead that hands work to agents.
fn lead_and_roles(flow: &Flow) -> Option<String> {
    let lead = flow.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::TeamLead(_)))?;
    let roles = flow
        .graph
        .wires
        .iter()
        .filter(|wire| wire.from.node == lead.id && wire.kind == dove_flow::WireKind::HandsWorkTo)
        .map(|wire| &wire.to.node)
        .collect::<BTreeSet<_>>()
        .len();
    (roles > 0).then(|| format!("a lead and {roles} {}", if roles == 1 { "role" } else { "roles" }))
}

/// "used 31 times"; nothing before a first run.
pub fn used(runs: usize) -> Option<String> {
    match runs {
        0 => None,
        1 => Some("used once".into()),
        n => Some(format!("used {n} times")),
    }
}

// The look.

/// A hue of the design's palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hue {
    Blue,
    Indigo,
    Orange,
    Teal,
    Pink,
    Green,
    Yellow,
    Grey,
    Red,
}

impl Hue {
    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            Hue::Blue => t.blue,
            Hue::Indigo => t.indigo,
            Hue::Orange => t.git_conflict,
            Hue::Teal => t.teal,
            Hue::Pink => t.pink,
            Hue::Green => t.green,
            Hue::Yellow => t.yellow,
            Hue::Grey => t.text_muted,
            Hue::Red => t.red,
        }
    }

    /// The tile behind an icon: the hue at 0x2e.
    pub fn tile(self, t: &Tokens) -> Hsla {
        with_alpha(self.color(t), 0x2e)
    }
}

/// A gallery template's icon and hue.
pub fn template_look(id: &str) -> (IconName, Hue) {
    match id {
        "fix-failing-tests" => (IconName::FlaskConical, Hue::Indigo),
        "review-a-pull-request" => (IconName::GitPullRequest, Hue::Teal),
        "port-a-file" => (IconName::RefreshCw, Hue::Teal),
        "nightly-updates" => (IconName::RotateCcwClock, Hue::Orange),
        "explain-a-codebase" => (IconName::Lightbulb, Hue::Indigo),
        "second-opinion" => (IconName::Columns2, Hue::Teal),
        "reverse-a-function" => (IconName::Braces, Hue::Yellow),
        "write-docs-for-changes" => (IconName::FileText, Hue::Grey),
        "triage-new-issues" => (IconName::Bug, Hue::Red),
        _ => (IconName::Workflow, Hue::Blue),
    }
}

/// A flow's icon and hue: the Default team's robot; else its template's;
/// else from what it does (a PR trigger, two answers at once, a tool
/// server, a schedule), else a lightbulb.
pub fn look(at: &FlowRef, flow: Option<&Flow>) -> (IconName, Hue) {
    if *at == FlowRef::Builtin {
        return (IconName::Bot, Hue::Blue);
    }
    let Some(flow) = flow else { return (IconName::TriangleAlert, Hue::Red) };
    if let Some(template) = flow.template.as_deref().filter(|id| dove_flow::gallery::GALLERY.iter().any(|entry| entry.id == *id)) {
        return template_look(template);
    }
    let has = |test: &dyn Fn(&NodeKind) -> bool| flow.graph.nodes.iter().any(|node| test(&node.kind));
    if has(&|kind| matches!(kind, NodeKind::OnPrComment { .. } | NodeKind::OnPullRequest { .. })) {
        (IconName::GitPullRequest, Hue::Pink)
    } else if has(&|kind| matches!(kind, NodeKind::Parallel { .. })) {
        (IconName::Columns2, Hue::Teal)
    } else if agents(flow).any(|agent| matches!(&agent.tools.mcp, McpGrants::Some(map) if !map.is_empty())) {
        (IconName::GitFork, Hue::Orange)
    } else if has(&|kind| matches!(kind, NodeKind::OnSchedule { .. })) {
        (IconName::RotateCcwClock, Hue::Orange)
    } else {
        (IconName::Lightbulb, Hue::Indigo)
    }
}

/// Matches the search: name or description, any case.
pub fn matches(entry: &Entry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || entry.name.to_lowercase().contains(&query)
        || entry.flow.as_ref().is_some_and(|flow| flow.summary.to_lowercase().contains(&query))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn choice(id: &str, name: &str, price: f64) -> ModelChoice {
        ModelChoice {
            id: id.into(),
            name: name.to_owned().into(),
            provider: provider_of(id).into(),
            note: SharedString::default(),
            group: SharedString::default(),
            price: Some(price),
            context: 200_000,
            images: false,
        }
    }

    fn models() -> Models {
        Models {
            connected: vec![
                choice("anthropic/claude-opus-5-5", "Claude Opus 5.5", 4.),
                choice("anthropic/claude-haiku-5", "Claude Haiku 5", 1.),
                choice("openai/gpt-5", "GPT-5", 2.),
                choice("google/gemini-3-pro", "Gemini 3 Pro", 2.),
                choice("deepseek/deepseek-v4", "DeepSeek V4", 0.5),
            ],
            unconnected: vec![choice("mistral/mistral-large", "Mistral Large", 2.)],
            roles: vec![("worker".into(), "anthropic/claude-haiku-5".into()), ("runner".into(), "anthropic/claude-haiku-5".into())],
            providers: vec![("mistral".into(), "Mistral (API key)".into())],
        }
    }

    fn gallery(id: &str) -> Flow {
        dove_flow::gallery::gallery(id).unwrap()
    }

    /// The card's line says how a flow starts or what's in it, and what it
    /// uses, the way the design's cards do.
    #[test]
    fn card_lines_read_as_the_design() {
        let models = models();
        assert_eq!(shape(&gallery("second-opinion"), &models), "3 steps · 3 providers");
        assert_eq!(shape(&gallery("reverse-a-function"), &models), "3 steps · uses IDA");
        assert_eq!(shape(&gallery("review-a-pull-request"), &models), "starts when a PR opens");
        assert_eq!(shape(&gallery("explain-a-codebase"), &models), "a lead and 1 role");
        assert_eq!(shape(&gallery("fix-failing-tests"), &models), "3 steps");
        assert_eq!(used(0), None);
        assert_eq!(used(31).as_deref(), Some("used 31 times"));
    }

    /// A model of a provider that isn't connected keeps the flow from
    /// running, said by the provider's name; role models resolve to the
    /// user's.
    #[test]
    fn a_flow_on_an_unconnected_provider_says_so() {
        let models = models();
        let mut flow = gallery("fix-failing-tests");
        assert_eq!(blocker(&flow, &models), None);
        assert_eq!(models.name("@worker"), "Haiku 5");
        for node in &mut flow.graph.nodes {
            if let NodeKind::Agent(agent) = &mut node.kind {
                agent.model = "mistral/mistral-large".into();
            }
        }
        assert_eq!(blocker(&flow, &models).as_deref(), Some("Mistral isn't connected"));
    }

    /// Costs round to five cents.
    #[test]
    fn costs_round_to_five_cents() {
        assert_eq!(money(0.6123), "$0.60");
        assert_eq!(money(0.001), "$0.05");
        assert_eq!(range(0.4), "About $0.20 to $0.60 a run");
    }

    #[test]
    fn a_projects_own_flow_is_not_offered_for_every_project() {
        assert!(FlowRef::Builtin.for_every_project());
        assert!(FlowRef::User(FlowId::new("review")).for_every_project());
        assert!(!FlowRef::Project(PathBuf::from("/code/shop/.dove/flows/review.json")).for_every_project());
    }
}
