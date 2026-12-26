//! Add a flow (frame "Agents · Flows · adding a shared flow", the sheet's
//! "Paste a flow"): from a link (a GitHub file or repository, or any URL
//! of a flow's JSON), a file or pasted text. Before anything is added it
//! shows what the flow is (its graph, who shared it, its stars), each of
//! its models matched to one the user has (change any), the tool servers it
//! needs that aren't installed (Skip: its nodes stay off; Install), and the
//! commands it runs. Add to: this project (`.dove/flows`, shared through
//! git) or just me.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use dove_flow::{
    Flow,
    diff::{Mark, node_title},
    model::{McpGrants, NodeId, NodeKind},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Look, button, data::Models, dialog, gallery_view::brand, thumb};
use crate::{
    ai::picker,
    kit::{Menu, MenuEvent, MenuItem},
    project::NoticeLevel,
    theme::{tokens, with_alpha},
    workspace::notify,
};

/// Open Add a flow, on its link tab (with `link` filled in and read).
pub fn open(link: Option<String>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| AddFlow::new(link, window, cx));
    dialog::show(view.into(), 640., 91., window, cx);
}

// Reading a link.

/// How long a link may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// GitHub's API: `https://api.github.com`, or under automation
/// (`DOVE_AUTOMATION=1`) `DOVE_GITHUB_API` when set, a test's local stand-in.
pub(crate) fn github_api() -> String {
    let automation = std::env::var_os("DOVE_AUTOMATION").is_some_and(|value| value == "1");
    automation
        .then(|| std::env::var("DOVE_GITHUB_API").ok())
        .flatten()
        .map(|url| url.trim_end_matches('/').to_owned())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| "https://api.github.com".to_owned())
}

/// GET `url`'s text (GitHub's API wants a user agent).
pub(crate) fn fetch_text(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).build().into();
    let mut response = agent
        .get(url)
        .header("user-agent", concat!("dove/", env!("CARGO_PKG_VERSION")))
        .header("accept", "application/vnd.github+json, application/json;q=0.9, */*;q=0.5")
        .call()
        .map_err(|error| match error {
            ureq::Error::StatusCode(404) => "Nothing is there (404).".to_owned(),
            ureq::Error::StatusCode(403) => "GitHub said no for now (403); try again in a minute.".to_owned(),
            error => error.to_string(),
        })?;
    response.body_mut().read_to_string().map_err(|error| error.to_string())
}

/// What a link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Link {
    /// A file on GitHub: its raw text's URL.
    GitHubFile { owner: String, repo: String, raw: String },
    /// A repository: its flows are looked for.
    GitHubRepo { owner: String, repo: String },
    /// Any other URL, read as it is.
    Other(String),
}

pub(crate) fn link(text: &str) -> Option<Link> {
    let text = text.trim().trim_end_matches('/');
    if !(text.starts_with("https://") || text.starts_with("http://")) {
        return None;
    }
    let rest = text.split_once("://")?.1;
    let mut parts = rest.split('/');
    let host = parts.next()?;
    let path: Vec<&str> = parts.collect();
    match (host, path.as_slice()) {
        ("github.com" | "www.github.com", [owner, repo]) => {
            Some(Link::GitHubRepo { owner: (*owner).into(), repo: repo.trim_end_matches(".git").into() })
        }
        ("github.com" | "www.github.com", [owner, repo, "blob" | "raw", reference, file @ ..]) if !file.is_empty() => {
            Some(Link::GitHubFile {
                owner: (*owner).into(),
                repo: (*repo).into(),
                raw: format!("https://raw.githubusercontent.com/{owner}/{repo}/{reference}/{}", file.join("/")),
            })
        }
        ("raw.githubusercontent.com", [owner, repo, ..]) => {
            Some(Link::GitHubFile { owner: (*owner).into(), repo: (*repo).into(), raw: text.into() })
        }
        _ => Some(Link::Other(text.into())),
    }
}

/// What a link brought: the flow and who shared it.
#[derive(Clone, Debug)]
struct Fetched {
    flow: Flow,
    owner: Option<String>,
    stars: Option<u64>,
}

/// Reads the flow behind `link` (blocking).
fn read_link(link: &Link) -> Result<Fetched, String> {
    let stars = |owner: &str, repo: &str| {
        fetch_text(&format!("{}/repos/{owner}/{repo}", github_api()))
            .ok()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
            .and_then(|value| value.get("stargazers_count").and_then(serde_json::Value::as_u64))
    };
    match link {
        Link::Other(url) => Ok(Fetched { flow: parse(&fetch_text(url)?)?, owner: None, stars: None }),
        Link::GitHubFile { owner, repo, raw } => {
            Ok(Fetched { flow: parse(&fetch_text(raw)?)?, owner: Some(owner.clone()), stars: stars(owner, repo) })
        }
        Link::GitHubRepo { owner, repo } => {
            // Its flows: `.dove/flows`, `flows`, then the root.
            for dir in [".dove/flows", "flows", ""] {
                let Ok(json) = fetch_text(&format!("{}/repos/{owner}/{repo}/contents/{dir}", github_api())) else { continue };
                let Ok(serde_json::Value::Array(files)) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
                for file in files {
                    let name = file.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
                    let Some(url) = file.get("download_url").and_then(serde_json::Value::as_str) else { continue };
                    if !(name.ends_with(".json") || name.ends_with(".dove-flow")) {
                        continue;
                    }
                    if let Ok(flow) = fetch_text(url).and_then(|text| parse(&text)) {
                        return Ok(Fetched { flow, owner: Some(owner.clone()), stars: stars(owner, repo) });
                    }
                }
            }
            Err(format!("{owner}/{repo} has no Dove flow in .dove/flows, flows or its top folder."))
        }
    }
}

fn parse(text: &str) -> Result<Flow, String> {
    dove_flow::parse(text).map_err(|error| error.to_string())
}

// What a flow needs.

/// How a flow's model matches the user's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Status {
    /// It runs as it is (or on the role's model).
    Ready,
    /// Its provider isn't connected here; another model is picked.
    NoKey { provider: String },
}

/// One agent's model, as the dialog lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ModelRow {
    pub node: NodeId,
    pub role: String,
    /// What the flow says: "claude-opus-5.5", "qwen3-coder · Groq".
    pub wanted: String,
    /// The model it will run on here (`provider/id`), if any.
    pub matched: Option<Arc<str>>,
    pub status: Status,
}

/// Every node of `flow`: its own graph's and each team's.
fn nodes(flow: &Flow) -> impl Iterator<Item = &dove_flow::model::Node> {
    std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph)).flat_map(|graph| &graph.nodes)
}

/// Each agent's model matched to the user's: the same model, or the same
/// model through another connected provider (OpenRouter), else the
/// connected model closest by name.
pub(crate) fn match_models(flow: &Flow, models: &Models) -> Vec<ModelRow> {
    nodes(flow)
        .filter_map(|node| Some((node, node.kind.agent()?)))
        .map(|(node, agent)| {
            let selector = agent.model.split(':').next().unwrap_or_default().trim().to_owned();
            let role = node_title(node);
            if selector.starts_with('@') || selector.is_empty() {
                let matched = models.resolve(&selector);
                return ModelRow { node: node.id.clone(), role, wanted: selector, matched, status: Status::Ready };
            }
            let (provider, id) = selector.split_once('/').unwrap_or(("", selector.as_str()));
            let exact = models.connected.iter().find(|choice| *choice.id == selector);
            let via = || models.connected.iter().find(|choice| choice.id.rsplit('/').next() == Some(id));
            match exact.or_else(via) {
                Some(choice) => {
                    ModelRow { node: node.id.clone(), role, wanted: id.to_owned(), matched: Some(choice.id.clone()), status: Status::Ready }
                }
                None => {
                    let provider_name = models.provider_name(provider);
                    let matched = closest(id, models);
                    ModelRow {
                        node: node.id.clone(),
                        role,
                        wanted: if provider.is_empty() { id.to_owned() } else { format!("{id} · {provider_name}") },
                        matched,
                        status: Status::NoKey { provider: provider_name },
                    }
                }
            }
        })
        .collect()
}

/// The connected model whose id shares the longest leading word with `id`
/// (`qwen3-coder` → a `qwen3…`), else the lead's.
fn closest(id: &str, models: &Models) -> Option<Arc<str>> {
    let family = id.split(['-', '.', '_']).next().unwrap_or(id).to_lowercase();
    let same =
        models.connected.iter().find(|choice| choice.id.rsplit('/').next().is_some_and(|other| other.to_lowercase().starts_with(&family)));
    same.map(|choice| choice.id.clone())
        .or_else(|| models.resolve("@lead"))
        .or_else(|| models.connected.first().map(|choice| choice.id.clone()))
}

/// The tool servers the flow's nodes use, with the nodes that use each.
pub(crate) fn servers(flow: &Flow) -> BTreeMap<String, Vec<NodeId>> {
    let mut out: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();
    for node in nodes(flow) {
        let used: Vec<String> = match &node.kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => match &agent.tools.mcp {
                McpGrants::Some(map) => map.keys().cloned().collect(),
                McpGrants::All => Vec::new(),
            },
            NodeKind::McpTool { server, .. } => vec![server.clone()],
            _ => Vec::new(),
        };
        for server in used {
            out.entry(server).or_default().push(node.id.clone());
        }
    }
    out
}

/// The programs its command nodes run: "ghidra-headless", "cargo fuzz".
pub(crate) fn commands(flow: &Flow) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for node in nodes(flow) {
        let NodeKind::RunCommand { command, .. } = &node.kind else { continue };
        let mut words = command.split_whitespace();
        let Some(program) = words.next() else { continue };
        let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let sub = words.next().filter(|word| word.chars().all(|c| c.is_ascii_lowercase() || c == '-') && !word.starts_with('-'));
        let said = match sub {
            Some(sub) => format!("{program} {sub}"),
            None => program.to_owned(),
        };
        if !out.contains(&said) {
            out.push(said);
        }
    }
    out
}

/// The flow as it will be added: each agent on its picked model, the nodes
/// that need a server that isn't installed turned off, where it came from.
pub(crate) fn prepared(flow: &Flow, models: &BTreeMap<NodeId, Arc<str>>, missing: &BTreeSet<String>, origin: &str) -> Flow {
    let mut flow = flow.clone();
    let off: BTreeSet<NodeId> =
        servers(&flow).into_iter().filter(|(server, _)| missing.contains(server)).flat_map(|(_, nodes)| nodes).collect();
    for node in
        std::iter::once(&mut flow.graph).chain(flow.swarms.values_mut().map(|swarm| &mut swarm.graph)).flat_map(|graph| &mut graph.nodes)
    {
        if let (Some(model), NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) = (models.get(&node.id), &mut node.kind) {
            agent.model = model.to_string();
        }
        if off.contains(&node.id) {
            node.off = true;
        }
    }
    flow.origin = Some(origin.to_owned());
    flow
}

/// "A Dove flow: Ghidra to Rust, 6 nodes, 3 models."
pub(crate) fn recognised(flow: &Flow) -> String {
    let models: BTreeSet<&str> = flow.graph.nodes.iter().filter_map(|node| node.kind.agent()).map(|agent| agent.model.as_str()).collect();
    let nodes = flow.graph.nodes.len();
    format!(
        "A Dove flow: {}, {nodes} {}, {} {}.",
        flow.name,
        if nodes == 1 { "node" } else { "nodes" },
        models.len(),
        if models.len() == 1 { "model" } else { "models" }
    )
}

// The dialog.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Link,
    File,
    Paste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Project,
    Me,
}

enum State {
    Empty,
    Reading,
    Failed(String),
    /// Read; on the paste tab, waiting for Continue.
    Found {
        fetched: Fetched,
        origin: String,
        shown: bool,
    },
}

pub struct AddFlow {
    tab: Tab,
    link: Entity<InputState>,
    paste: Entity<TextareaState>,
    state: State,
    /// Models picked instead of the matched ones.
    picks: BTreeMap<NodeId, Arc<str>>,
    /// Missing servers the user said to skip (their card goes).
    skipped: BTreeSet<String>,
    dest: Dest,
    root: Option<PathBuf>,
    models: Models,
    menu: Option<(Entity<Menu>, Subscription)>,
    reading: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AddFlow {
    fn new(link: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/… a flow's file or repository"));
        let paste = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 8).placeholder("Paste a flow's JSON"));
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change | InputEvent::PressEnter { .. } if this.tab == Tab::Link => {
                    let text = input.read(cx).value().to_string();
                    // A flow's JSON pasted where a link goes: Dove recognises it.
                    if self::link(&text).is_none() && text.trim_start().starts_with('{') {
                        this.tab = Tab::Paste;
                        // The caret after the text, so typing goes on where it was.
                        this.paste.update(cx, |paste, cx| {
                            paste.set_value(text.clone(), window, cx);
                            paste.set_selected_range(text.len()..text.len(), cx);
                        });
                        this.link.update(cx, |link, cx| link.set_value("", window, cx));
                        let focus = this.paste.read(cx).focus_handle(cx);
                        focus.focus(window, cx);
                        this.pasted(&text, cx);
                        return;
                    }
                    this.read(&text, cx);
                }
                _ => {}
            }),
            // Only a change of the text: the box also notifies for its caret.
            cx.subscribe(&paste, |this, paste, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    let text = paste.read(cx).value().to_string();
                    this.pasted(&text, cx);
                }
            }),
        ];
        let root = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| {
            let project = deps.project.read(cx);
            (!project.is_none()).then(|| project.root().to_path_buf())
        });
        let mut this = Self {
            tab: Tab::Link,
            link: input,
            paste,
            state: State::Empty,
            picks: BTreeMap::new(),
            skipped: BTreeSet::new(),
            dest: if root.is_some() { Dest::Project } else { Dest::Me },
            root,
            models: Models::read(cx),
            menu: None,
            reading: None,
            _subscriptions: subscriptions,
        };
        if let Some(link) = link {
            this.link.update(cx, |input, cx| input.set_value(link.clone(), window, cx));
            this.read(&link, cx);
        }
        let focus = this.link.read(cx).focus_handle(cx);
        focus.focus(window, cx);
        this
    }

    /// Recognise what is in the paste box.
    fn pasted(&mut self, text: &str, cx: &mut Context<Self>) {
        self.picks.clear();
        self.skipped.clear();
        self.state = match parse(text) {
            _ if text.trim().is_empty() => State::Empty,
            Ok(flow) => State::Found { fetched: Fetched { flow, owner: None, stars: None }, origin: "pasted".into(), shown: false },
            Err(error) => State::Failed(error),
        };
        cx.notify();
    }

    /// Read the flow behind a link (when it is one).
    fn read(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(link) = link(text) else {
            self.state = if text.trim().is_empty() { State::Empty } else { State::Failed("Paste a link that starts with https://".into()) };
            self.reading = None;
            cx.notify();
            return;
        };
        if let State::Found { origin, .. } = &self.state
            && origin == text.trim()
        {
            return;
        }
        self.state = State::Reading;
        self.picks.clear();
        self.skipped.clear();
        let origin = text.trim().to_owned();
        self.reading = Some(cx.spawn(async move |this, cx| {
            // Wait for typing to stop before asking the network.
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let result = cx.background_executor().spawn(async move { read_link(&link) }).await;
            let _ = this.update(cx, |this, cx| {
                this.state = match result {
                    Ok(fetched) => State::Found { fetched, origin, shown: true },
                    Err(error) => State::Failed(error),
                };
                this.reading = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let picked =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Add flow".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let text = std::fs::read_to_string(&path).map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                this.picks.clear();
                this.skipped.clear();
                this.state = match text.and_then(|text| parse(&text)) {
                    Ok(flow) => State::Found {
                        fetched: Fetched { flow, owner: None, stars: None },
                        origin: path.display().to_string(),
                        shown: true,
                    },
                    Err(error) => State::Failed(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn installed(cx: &mut App) -> BTreeSet<String> {
        crate::ai::mcp::servers(cx).into_iter().map(|server| server.name).collect()
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Found { fetched, origin, .. } = &self.state else { return };
        let rows = match_models(&fetched.flow, &self.models);
        let mut models: BTreeMap<NodeId, Arc<str>> =
            rows.into_iter().filter(|row| row.status != Status::Ready).filter_map(|row| Some((row.node, row.matched?))).collect();
        models.extend(self.picks.clone());
        let installed = Self::installed(cx);
        let missing: BTreeSet<String> = servers(&fetched.flow).into_keys().filter(|server| !installed.contains(server)).collect();
        let flow = prepared(&fetched.flow, &models, &missing, origin);
        let added = match (self.dest, &self.root) {
            (Dest::Project, Some(root)) => dove_flow::project::create(root, &flow).map(|_| ()).map_err(|error| error.to_string()),
            _ => match dove_agents::native::agent_dir() {
                Some(dir) => dove_flow::store::FlowStore::open(&dir).create(flow).map(|_| ()).map_err(|error| error.to_string()),
                None => Err("no configuration folder".into()),
            },
        };
        match added {
            Ok(()) => {
                let name = fetched.flow.name.clone();
                crate::flow_triggers::FlowLibrary::refresh_global(cx);
                dialog::close(cx);
                notify(window, cx, NoticeLevel::Info, format!("Added {name}. It asks before its first run."));
            }
            Err(error) => {
                self.state = State::Failed(format!("It couldn't be added: {error}"));
                cx.notify();
            }
        }
    }

    fn open_menu(&mut self, items: Vec<MenuItem>, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx).width(240.));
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

    /// The model `node` runs on here, from the picker under the control `key`.
    fn pick_model(&mut self, node: NodeId, key: SharedString, current: Option<Arc<str>>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        picker::Request::new(key, current).tools().open(window, cx, move |model, _, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.picks.insert(node.clone(), model);
                cx.notify();
            });
        });
    }

    fn dest_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let pick = |dest: Dest| {
            let this = this.clone();
            move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    this.dest = dest;
                    cx.notify();
                });
            }
        };
        let items = vec![
            MenuItem::new("This project, in .dove/flows")
                .check_icon(self.dest == Dest::Project)
                .disabled(self.root.is_none())
                .on_select(pick(Dest::Project)),
            MenuItem::new("Just me, on this computer").check_icon(self.dest == Dest::Me).on_select(pick(Dest::Me)),
        ];
        self.open_menu(items, position, window, cx);
    }

    fn render_found(&self, fetched: &Fetched, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let flow = &fetched.flow;
        let mut out = Vec::new();
        let rows = match_models(flow, &self.models);
        let installed = crate::ai::mcp::servers(&mut *cx).into_iter().map(|server| server.name).collect::<BTreeSet<_>>();
        let missing: Vec<(String, Vec<NodeId>)> =
            servers(flow).into_iter().filter(|(server, _)| !installed.contains(server) && !self.skipped.contains(server)).collect();
        // The nodes that want something of you (a key, a tool), outlined in yellow.
        let attention: BTreeMap<NodeId, Mark> = rows
            .iter()
            .filter(|row| matches!(row.status, Status::NoKey { .. }) && !self.picks.contains_key(&row.node))
            .map(|row| row.node.clone())
            .chain(missing.iter().flat_map(|(_, nodes)| nodes.iter().cloned()))
            .map(|node| (node, Mark::Changed))
            .collect();
        // What it is, on the models picked so far.
        let picked = (!self.picks.is_empty()).then(|| prepared(flow, &self.picks, &BTreeSet::new(), ""));
        out.push(
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(t.surface_subtle)
                .border_1()
                .border_color(t.border_subtle)
                .child(thumb::thumbnail(picked.as_ref().unwrap_or(flow), 290., 96., &self.models, &attention, true, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(flow.name.clone()))
                        .when_some(fetched.owner.clone(), |this, owner| {
                            let stars = fetched.stars.map(|stars| format!(" · {stars} stars")).unwrap_or_default();
                            this.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(Icon::new(IconName::Github).size(px(14.)).text_color(t.text_muted))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{owner}{stars}"))),
                            )
                        })
                        .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(flow.summary.clone())),
                )
                .into_any_element(),
        );
        // Its models.
        if !rows.is_empty() {
            out.push(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .pb(px(4.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text_secondary)
                                    .child("Its models, matched to yours"),
                            )
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("change any")),
                    )
                    .children(rows.into_iter().enumerate().map(|(ix, row)| self.render_model_row(ix, row, cx)))
                    .into_any_element(),
            );
        }
        // Its tool servers.
        if !missing.is_empty() {
            out.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Tools it needs"))
                    .children(missing.into_iter().map(|(server, nodes)| {
                        let names: Vec<String> = nodes.iter().filter_map(|id| flow.graph.node(id)).map(node_title).collect();
                        let name = dove_agent::mcp::server_title(&server);
                        let skip = server.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .py(px(9.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(with_alpha(t.yellow, 0x0f))
                            .border_1()
                            .border_color(with_alpha(t.yellow, 0x4d))
                            .child(Icon::new(IconName::LayoutGrid).size(px(20.)).text_color(t.yellow))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap(px(2.))
                                    .child(div().text_size(px(12.5)).text_color(t.text).child(format!("{name} MCP server")))
                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                                        "Not installed. Without it, {} {} turned off.",
                                        names.join(" and "),
                                        if names.len() == 1 { "is" } else { "are" }
                                    ))),
                            )
                            .child(button(SharedString::from(format!("skip-{server}")), "Skip", Look::Outline, &t).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.skipped.insert(skip.clone());
                                    cx.notify();
                                },
                            )))
                            .child(button(SharedString::from(format!("install-{server}")), "Install", Look::Light, &t).on_click(
                                |_, window, cx| {
                                    // Settings › Tools and MCP servers: Add a server. The
                                    // card goes once it is there.
                                    if let Some(workspace) = super::workspace(cx) {
                                        window.defer(cx, move |window, cx| {
                                            workspace.update(cx, |workspace, cx| {
                                                workspace.open_settings_at(crate::settings::registry::Page::Tools, None, window, cx)
                                            });
                                        });
                                    }
                                },
                            ))
                    }))
                    .into_any_element(),
            );
        }
        // What it runs.
        let commands = commands(flow);
        if !commands.is_empty() {
            out.push(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .py(px(9.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .bg(t.surface_subtle)
                    .child(Icon::new(IconName::ShieldCheck).size(px(15.)).text_color(t.text_secondary))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap(px(2.))
                            .child(div().text_size(px(12.5)).text_color(t.text).child(format!("It runs commands: {}", commands.join(", "))))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(16.))
                                    .text_color(t.text_muted)
                                    .child("They still ask you first, the way your permission rules say. Nothing runs until you start it."),
                            ),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    fn render_model_row(&self, ix: usize, row: ModelRow, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let picked = self.picks.get(&row.node).cloned();
        let model = picked.clone().or(row.matched.clone());
        let model_id = model.as_deref().unwrap_or_default().to_owned();
        let name = model.as_deref().map(|id| self.models.name(id)).unwrap_or_else(|| "none connected".into());
        let provider = super::data::provider_of(&model_id).to_owned();
        let warn = matches!(row.status, Status::NoKey { .. }) && picked.is_none();
        let node = row.node.clone();
        let key: SharedString = format!("add-model-{ix}").into();
        let open = picker::is_open(&key, cx);
        let face_key = key.clone();
        let select = div()
            .id(("add-model", ix))
            .role(accesskit::Role::ComboBox)
            .aria_label(format!("{}: {name}", row.role))
            .relative()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .h(px(29.))
            .pl(px(10.))
            .pr(px(8.))
            .rounded(px(6.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(if open { t.blue } else { t.border_default })
            .cursor_pointer()
            .child(brand(&model_id, &t))
            .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name.clone()))
            .child(Icon::new(IconName::ChevronDown).flex_none().size(px(12.)).text_color(t.text_muted))
            .child(picker::anchor(key.clone()))
            .on_click(cx.listener({
                let current = model.clone();
                move |this, _, window, cx| this.pick_model(node.clone(), face_key.clone(), current.clone(), window, cx)
            }));
        let shown: AnyElement = if warn || picked.is_some() {
            select.into_any_element()
        } else {
            let node = row.node.clone();
            div()
                .id(("add-model-plain", ix))
                .role(accesskit::Role::ComboBox)
                .aria_label(format!("{}: {name}", row.role))
                .relative()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .child(brand(&model_id, &t))
                .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(name))
                .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(self.models.provider_name(&provider)))
                .child(picker::anchor(key.clone()))
                .on_click(cx.listener(move |this, _, window, cx| this.pick_model(node.clone(), key.clone(), model.clone(), window, cx)))
                .into_any_element()
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(div().w(px(92.)).flex_none().truncate().text_size(px(12.5)).text_color(t.text).child(row.role))
            .child(
                div()
                    .w(px(170.))
                    .flex_none()
                    .truncate()
                    .font_family("JetBrains Mono")
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(row.wanted),
            )
            .child(Icon::new(IconName::ArrowRight).size(px(12.)).text_color(t.text_faint))
            .child(div().flex().flex_1().min_w_0().items_center().gap(px(8.)).child(shown).when_some(
                match (&row.status, warn) {
                    (Status::NoKey { provider }, true) => Some(provider.clone()),
                    _ => None,
                },
                |this, provider| this.child(div().flex_none().text_size(px(11.5)).text_color(t.yellow).child(format!("no {provider} key"))),
            ))
            .child(if warn {
                Icon::new(IconName::TriangleAlert).flex_none().size(px(14.)).text_color(t.yellow)
            } else {
                Icon::new(IconName::CircleCheck).flex_none().size(px(14.)).text_color(t.green)
            })
            .into_any_element()
    }
}

impl Render for AddFlow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let tab = |id: &'static str, label: &'static str, which: Tab, this: &Self| {
            let on = this.tab == which;
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(21.))
                .px(px(10.))
                .rounded(px(5.))
                .text_size(px(12.))
                .when(on, |el| el.bg(t.surface_active).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!on, |el| el.text_color(t.text_secondary).cursor_pointer().hover(|el| el.bg(t.surface_hover)))
                .child(label)
        };
        let tabs = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(t.surface_subtle)
            .child(tab("add-link", "From a link", Tab::Link, self).on_click(cx.listener(|this, _, _, cx| {
                this.tab = Tab::Link;
                let text = this.link.read(cx).value().to_string();
                this.read(&text, cx);
            })))
            .child(tab("add-file", "From a file", Tab::File, self).on_click(cx.listener(|this, _, _, cx| {
                this.tab = Tab::File;
                this.state = State::Empty;
                cx.notify();
            })))
            .child(tab("add-paste", "Paste it", Tab::Paste, self).on_click(cx.listener(|this, _, _, cx| {
                this.tab = Tab::Paste;
                let text = this.paste.read(cx).value().to_string();
                this.pasted(&text, cx);
            })));
        let valid = matches!(self.state, State::Found { .. });
        let source: AnyElement = match self.tab {
            Tab::Link => div()
                .flex()
                .items_center()
                .gap(px(7.))
                .h(px(32.))
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.input_bg)
                .border(px(1.5))
                .border_color(t.blue)
                .child(div().flex_1().min_w_0().child(Input::new(&self.link).appearance(false).px_0().py_0().text_size(px(12.5))))
                .when(valid, |this| this.child(Icon::new(IconName::CircleCheck).size(px(14.)).text_color(t.green)))
                .when(matches!(self.state, State::Reading), |this| {
                    this.child(div().text_size(px(11.5)).text_color(t.text_muted).child("Reading…"))
                })
                .into_any_element(),
            Tab::File => div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    button("add-choose-file", "Choose a file…", Look::Outline, &t)
                        .on_click(cx.listener(|this, _, _, cx| this.choose_file(cx))),
                )
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(match &self.state {
                    State::Found { origin, .. } => origin.clone(),
                    _ => "A flow's .json or .dove-flow file".into(),
                }))
                .into_any_element(),
            Tab::Paste => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .p(px(8.))
                        .rounded(px(7.))
                        .bg(t.input_bg)
                        .border(px(1.5))
                        .border_color(t.blue)
                        .font_family("JetBrains Mono")
                        .text_size(px(11.5))
                        .child(Textarea::new(&self.paste).appearance(false)),
                )
                .child(div().flex().items_center().gap(px(6.)).map(|this| {
                    match &self.state {
                        State::Found { fetched, .. } => this
                            .child(Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.green))
                            .child(div().text_size(px(12.)).text_color(t.text).child(recognised(&fetched.flow)))
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Next: match models")),
                        State::Failed(error) => this
                            .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.yellow))
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("Not a Dove flow: {error}"))),
                        _ => this,
                    }
                }))
                .into_any_element(),
        };
        let mut body =
            div().flex().flex_col().gap(px(14.)).pt(px(18.)).px(px(20.)).pb(px(20.)).child(div().flex().child(tabs)).child(source);
        let mut shown = false;
        match &self.state {
            State::Found { fetched, shown: true, .. } => {
                shown = true;
                let parts = self.render_found(&fetched.clone(), cx);
                body = body.children(parts);
            }
            State::Failed(error) if self.tab != Tab::Paste => {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.yellow))
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(error.clone())),
                );
            }
            _ => {}
        }
        let dest = match self.dest {
            Dest::Project => "This project, in .dove/flows",
            Dest::Me => "Just me, on this computer",
        };
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pt(px(12.))
            .pr(px(16.))
            .pb(px(12.))
            .pl(px(20.))
            .border_t_1()
            .border_color(t.border_subtle)
            .when(shown, |this| {
                this.child(div().text_size(px(12.)).text_color(t.text_muted).child("Add to")).child(
                    div()
                        .id("add-dest")
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(25.))
                        .pl(px(10.))
                        .pr(px(8.))
                        .rounded(px(6.))
                        .bg(t.surface_subtle)
                        .border_1()
                        .border_color(t.border_default)
                        .cursor_pointer()
                        .child(div().text_size(px(12.5)).text_color(t.text).child(dest))
                        .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted))
                        .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                            let at = event.position();
                            this.dest_menu(point(at.x - px(80.), at.y + px(14.)), window, cx);
                        })),
                )
            })
            .child(div().flex_1())
            .child(button("add-cancel", "Cancel", Look::Outline, &t).on_click(|_, _, cx| dialog::close(cx)))
            .map(|this| {
                if self.tab == Tab::Paste && !shown {
                    this.child(button("add-continue", "Continue", Look::Blue, &t).when(!valid, |this| this.opacity(0.5)).on_click(
                        cx.listener(|this, _, _, cx| {
                            if let State::Found { shown, .. } = &mut this.state {
                                *shown = true;
                                cx.notify();
                            }
                        }),
                    ))
                } else {
                    this.child(
                        button("add-add", "Add flow", Look::Blue, &t)
                            .when(!valid, |this| this.opacity(0.5))
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    )
                }
            });
        div()
            .flex()
            .flex_col()
            .min_h_0()
            .max_h(px(760.))
            .child(dialog::head(IconName::ArrowDown, "Add a flow", cx))
            .child(div().id("add-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .child(footer)
            .when_some(self.menu.as_ref(), |this, (menu, _)| this.child(crate::kit::menu_overlay(menu, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::ModelChoice;
    use std::prelude::rust_2024::test;

    #[test]
    fn links_read_as_what_they_point_at() {
        assert_eq!(
            link("https://github.com/sam-re/dove-flows/blob/main/ghidra-to-rust.json"),
            Some(Link::GitHubFile {
                owner: "sam-re".into(),
                repo: "dove-flows".into(),
                raw: "https://raw.githubusercontent.com/sam-re/dove-flows/main/ghidra-to-rust.json".into()
            })
        );
        assert_eq!(
            link("https://github.com/sam-re/dove-flows/"),
            Some(Link::GitHubRepo { owner: "sam-re".into(), repo: "dove-flows".into() })
        );
        assert_eq!(link("https://example.com/f.json"), Some(Link::Other("https://example.com/f.json".into())));
        assert_eq!(link("sam-re/dove-flows"), None);
    }

    fn choice(id: &str, name: &str) -> ModelChoice {
        ModelChoice {
            id: id.into(),
            name: name.to_owned().into(),
            provider: super::super::data::provider_of(id).into(),
            note: SharedString::default(),
            group: SharedString::default(),
            price: Some(1.),
            context: 1,
            images: false,
            efforts: Vec::new(),
        }
    }

    fn flow() -> Flow {
        let mut flow = dove_flow::gallery::gallery("reverse-a-function").unwrap();
        for node in &mut flow.graph.nodes {
            if let NodeKind::Agent(agent) = &mut node.kind {
                agent.model = match agent.role.as_str() {
                    "Analyst" => "groq/qwen3-coder".into(),
                    "Reverser" => "anthropic/claude-opus-5-5".into(),
                    _ => "deepseek/deepseek-v4".into(),
                };
            }
            if let NodeKind::Agent(agent) = &mut node.kind
                && agent.role == "Coder"
            {
                agent.tools.builtin.clear();
            }
        }
        flow.graph.nodes.push(dove_flow::model::Node::new(
            NodeId::new("fuzz"),
            [0., 0.],
            NodeKind::RunCommand { title: "Fuzz".into(), command: "cargo fuzz run parse -- -max_total_time=60".into(), timeout_secs: None },
        ));
        flow.graph.nodes.push(dove_flow::model::Node::new(
            NodeId::new("ghidra"),
            [0., 0.],
            NodeKind::RunCommand { title: "Ghidra".into(), command: "/opt/ghidra/ghidra-headless /tmp/p x".into(), timeout_secs: None },
        ));
        flow
    }

    /// A model the user has matches as it is; one through another provider
    /// matches there; one of a provider not connected falls back to the
    /// closest and says which key is missing.
    #[test]
    fn models_match_to_the_users() {
        let models = Models {
            connected: vec![
                choice("anthropic/claude-opus-5-5", "Claude Opus 5.5"),
                choice("openrouter/deepseek-v4", "DeepSeek V4"),
                choice("ollama/qwen3-coder-30b", "qwen3-coder 30B"),
            ],
            providers: vec![("groq".into(), "Groq".into())],
            ..Models::default()
        };
        let rows: Vec<(String, String, Option<String>, Status)> = match_models(&flow(), &models)
            .into_iter()
            .map(|row| (row.role, row.wanted, row.matched.map(|id| id.to_string()), row.status))
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "Analyst".into(),
                    "qwen3-coder · Groq".into(),
                    Some("ollama/qwen3-coder-30b".into()),
                    Status::NoKey { provider: "Groq".into() }
                ),
                ("Reverser".into(), "claude-opus-5-5".into(), Some("anthropic/claude-opus-5-5".into()), Status::Ready),
                ("Coder".into(), "deepseek-v4".into(), Some("openrouter/deepseek-v4".into()), Status::Ready),
            ]
        );
    }

    /// What it runs is said by program; a server that isn't installed turns
    /// its nodes off, the picked models go in, and it remembers its origin.
    #[test]
    fn the_added_flow_is_ready_to_ask_first() {
        let flow = flow();
        assert_eq!(commands(&flow), ["cargo fuzz", "ghidra-headless"]);
        assert_eq!(servers(&flow).keys().collect::<Vec<_>>(), ["ida"]);
        let picks = BTreeMap::from([(NodeId::new("reverser"), Arc::<str>::from("anthropic/claude-haiku-5"))]);
        let added = prepared(&flow, &picks, &BTreeSet::from(["ida".to_owned()]), "https://github.com/sam-re/x");
        let node = |id: &str| added.graph.node(&NodeId::new(id)).unwrap();
        assert!(node("analyst").off);
        assert!(!node("reverser").off);
        assert_eq!(node("reverser").kind.agent().unwrap().model, "anthropic/claude-haiku-5");
        assert_eq!(added.origin.as_deref(), Some("https://github.com/sam-re/x"));
        assert_eq!(recognised(&flow), "A Dove flow: Reverse a function, 7 nodes, 3 models.");
    }

    /// What sits inside a team is listed and prepared like the rest.
    #[test]
    fn a_teams_agents_servers_and_commands_are_listed() {
        let mut flow = flow();
        let moved = |node: &dove_flow::model::Node| ["analyst", "ghidra"].contains(&node.id.as_str());
        let inside: Vec<dove_flow::model::Node> = flow.graph.nodes.iter().filter(|node| moved(node)).cloned().collect();
        flow.graph.nodes.retain(|node| !moved(node));
        assert_eq!(inside.len(), 2);
        let team = dove_flow::model::Swarm {
            name: "Team".into(),
            graph: dove_flow::model::Graph { nodes: inside, ..Default::default() },
            ..Default::default()
        };
        flow.swarms.insert(dove_flow::model::SwarmId::new("team"), team);
        assert_eq!(commands(&flow), ["cargo fuzz", "ghidra-headless"]);
        assert_eq!(servers(&flow).keys().collect::<Vec<_>>(), ["ida"]);
        let roles: Vec<String> = match_models(&flow, &Models::default()).into_iter().map(|row| row.role).collect();
        assert!(roles.contains(&"Analyst".to_owned()), "{roles:?}");
        let picks = BTreeMap::from([(NodeId::new("analyst"), Arc::<str>::from("anthropic/claude-haiku-5"))]);
        let added = prepared(&flow, &picks, &BTreeSet::from(["ida".to_owned()]), "pasted");
        let analyst = added.swarms.values().find_map(|swarm| swarm.graph.node(&NodeId::new("analyst"))).unwrap();
        assert!(analyst.off, "its server isn't installed");
        assert_eq!(analyst.kind.agent().unwrap().model, "anthropic/claude-haiku-5");
    }
}
