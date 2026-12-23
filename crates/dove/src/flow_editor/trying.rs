//! Try it (138643): the flow runs for real on a sample request, in a copy
//! of the project's files (a git worktree beside its tasks' worktrees), with the
//! canvas showing each node's state as it goes. The left panel follows the
//! run ("Trying the flow · node 2 of 7", what it was tried with, each node
//! with its time and cost, what it has cost so far, earlier tries); the
//! right panel shows the selected node's part of it (what it got, whom it
//! asked, what it's doing). When it ends, its changes are yours to keep
//! (applied to the project) or throw away.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{FlowChoice, MessageKind, NodeState, TriggerPayload};
use dove_flow::model::{Flow, Graph, Node, NodeId, NodeKind, WireId, WireKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    canvas::FlowCanvas,
    doc::{FlowDoc, Place, Selection},
    geometry, models,
    node_card::{hue, node_icon},
    run_view, ui,
};
use crate::{
    agents::{AgentSession, AgentStore},
    theme::{Tokens, tokens, with_alpha},
};

const TICK: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub enum TryingEvent {
    /// The panel's ×: back to editing.
    Close,
    /// "Earlier tries": the Runs tab.
    Earlier,
    Notice(SharedString),
}

/// What happens to the copy's changes once the try ends.
#[derive(Clone, Debug, PartialEq)]
enum Changes {
    /// Running, or not looked at yet.
    Unknown,
    /// It changed these many files.
    Some(usize),
    None,
    Kept,
    Thrown,
}

pub struct Trying {
    doc: Entity<FlowDoc>,
    canvas: Entity<FlowCanvas>,
    cwd: Option<PathBuf>,
    request: Entity<TextareaState>,
    session: Option<Entity<AgentSession>>,
    /// The worktree it runs in, and the project it's a copy of.
    copy: Option<(PathBuf, PathBuf)>,
    changes: Changes,
    starting: bool,
    finished: bool,
    /// When each node (by path) started and ended.
    times: HashMap<Arc<str>, (Instant, Option<Instant>)>,
    fed: Option<u64>,
    /// What each top-level wire carried on the tries so far (`212 lines`), for the pins' tips.
    carried: HashMap<WireId, String>,
    earlier: usize,
    ticker: Option<Task<()>>,
    work: Option<Task<()>>,
    _session_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TryingEvent> for Trying {}

/// The nodes in the order a run reaches them: from the triggers along the
/// wires, then the rest as they're listed.
pub fn run_order(graph: &Graph) -> Vec<NodeId> {
    let mut order: Vec<NodeId> = graph.nodes.iter().filter(|node| node.kind.is_trigger()).map(|node| node.id.clone()).collect();
    // What runs next first (Coder, then the check after it), then what only gets data.
    let passes: [fn(WireKind) -> bool; 2] = [|kind| kind == WireKind::RunsNext, |kind| kind != WireKind::CanTalk];
    for follows in passes {
        let mut at = 0;
        while at < order.len() {
            let id = order[at].clone();
            for wire in graph.wires.iter().filter(|wire| wire.from.node == id && follows(wire.kind) && wire.retry.is_none()) {
                if !order.contains(&wire.to.node) {
                    order.push(wire.to.node.clone());
                }
            }
            at += 1;
        }
    }
    for node in &graph.nodes {
        if !order.contains(&node.id) {
            order.push(node.id.clone());
        }
    }
    order
}

fn git(dir: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    dove_os::spawn::quiet(&mut command);
    command.output()
}

/// A detached worktree of `root` at its HEAD, under `dir`.
fn make_copy(root: &Path, dir: &Path) -> Result<PathBuf, String> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |at| at.as_millis());
    let path = dir.join(format!("try-{stamp}"));
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    dove_git::worktree::add_detached(root, &path, "HEAD", true).map_err(|err| format!("{err:#}"))?;
    Ok(path)
}

/// The repository `dir` is in: its top folder, and where `dir` is inside it
/// (empty at the top, `crates/app/` in a subfolder).
fn repo_of(dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let out = git(dir, &["rev-parse", "--show-toplevel", "--show-prefix"]).map_err(|err| err.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let top = lines.next().filter(|top| !top.is_empty()).ok_or("git didn't say where the repository is")?;
    Ok((PathBuf::from(top), PathBuf::from(lines.next().unwrap_or_default())))
}

/// Whether `dir` is in a git repository, at its top or in a subfolder.
fn in_repo(dir: &Path) -> bool {
    dir.ancestors().any(|dir| dir.join(".git").exists())
}

/// What the copy changed, as a patch (`None`: nothing).
fn copy_patch(copy: &Path) -> Result<Option<Vec<u8>>, String> {
    let add = git(copy, &["add", "-A"]).map_err(|err| err.to_string())?;
    if !add.status.success() {
        return Err(String::from_utf8_lossy(&add.stderr).trim().to_owned());
    }
    let diff = git(copy, &["diff", "--cached", "--binary", "HEAD"]).map_err(|err| err.to_string())?;
    Ok((!diff.stdout.is_empty()).then_some(diff.stdout))
}

fn changed_files(patch: &[u8]) -> usize {
    String::from_utf8_lossy(patch).lines().filter(|line| line.starts_with("diff --git ")).count()
}

/// A finished agent's report as its parent got it, without the envelope
/// around its output.
fn report_output(report: &str) -> &str {
    match report.split_once("<output>\n").and_then(|(_, rest)| rest.rsplit_once("\n</output>")) {
        Some((output, _)) => output.trim(),
        None => report.trim(),
    }
}

/// A session lead's name on the bus: `Flock`, or `Flock-2`… beside other
/// sessions.
fn is_lead_name(name: &str) -> bool {
    name.strip_prefix("Flock").is_some_and(|rest| {
        rest.is_empty() || rest.strip_prefix('-').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// `path`'s state as the try shows it. A node with no agent of its own is
/// the task's own agent's: when that agent asks you something (none of
/// the agents does), the node needs you, though the run still has it at
/// work.
fn shown_state(session: &AgentSession, path: &str, state: NodeState) -> NodeState {
    let subagents = session.subagents();
    let own_agent = subagents.iter().any(|sub| sub.node.as_deref() == Some(path));
    let agent_asks = subagents.iter().any(|sub| sub.status == dove_agents::Status::NeedsYou);
    match state {
        NodeState::Running if !own_agent && !agent_asks && session.needs_you() => NodeState::NeedsYou,
        state => state,
    }
}

/// Apply the copy's changes to the project (`root`: its repository's top
/// folder). Plainly when they apply, which takes a file with your unstaged
/// edits beside the patch's; three-way when the files moved on since the
/// copy was made.
fn keep_copy(root: &Path, copy: &Path) -> Result<(), String> {
    let Some(patch) = copy_patch(copy)? else { return Ok(()) };
    let file = copy.with_extension("patch");
    std::fs::write(&file, &patch).map_err(|err| err.to_string())?;
    let file_arg = file.to_string_lossy().into_owned();
    let apply = |how: &[&str]| {
        let mut args = vec!["apply", "--whitespace=nowarn"];
        args.extend_from_slice(how);
        args.push(&file_arg);
        git(root, &args)
    };
    let out = match apply(&["--check"]) {
        Ok(check) if check.status.success() => apply(&[]),
        _ => apply(&["--3way"]),
    };
    let _ = std::fs::remove_file(&file);
    let out = out.map_err(|err| err.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

/// How big what `from` sent showed up in a node's `task` ("about 2K
/// tokens"): its section of the task's `# Inputs`, headed "pseudocode · from
/// Analyst" or just "Analyst".
fn carried_tokens(task: &str, from: &str) -> Option<String> {
    let (_, inputs) = task.split_once("# Inputs")?;
    let named = format!(" · from {from}");
    let body = inputs.split("\n## ").skip(1).find_map(|section| {
        let (heading, body) = section.split_once('\n').unwrap_or((section, ""));
        (heading.trim() == from || heading.trim().ends_with(&named)).then_some(body)
    })?;
    let tokens = body.trim().chars().count().div_ceil(4);
    Some(if tokens >= 1000 { format!("about {}K tokens", (tokens + 500) / 1000) } else { format!("about {tokens} tokens") })
}

impl Trying {
    pub fn new(
        doc: Entity<FlowDoc>,
        canvas: Entity<FlowCanvas>,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let flow = doc.read(cx).flow();
        let id = flow.id.clone();
        // Not the flow's own description (what Build with AI was asked): the
        // flow's first agent would take that as its job.
        let summary = flow.summary.clone();
        let request = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .submit_on_enter(true)
                .placeholder("What to try it with")
                .default_value(crate::flow_runs::runs_view::SAMPLE_REQUEST)
        });
        let subscriptions = vec![cx.subscribe_in(&request, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.start(window, cx);
            }
        })];
        let mut this = Self {
            doc,
            canvas,
            cwd,
            request,
            session: None,
            copy: None,
            changes: Changes::Unknown,
            starting: false,
            finished: false,
            times: HashMap::new(),
            fed: None,
            carried: HashMap::new(),
            earlier: 0,
            ticker: None,
            work: None,
            _session_subscription: None,
            _subscriptions: subscriptions,
        };
        // The last try's request, and how many there were.
        this.work = Some(cx.spawn_in(window, async move |this, cx| {
            let runs = cx
                .background_executor()
                .spawn(async move {
                    let now = chrono::Utc::now().timestamp_millis();
                    crate::flow_runs::store().map(|store| store.list(&id, now)).unwrap_or_default()
                })
                .await;
            let tries: Vec<_> = runs.into_iter().filter(|run| run.head.try_run).collect();
            let _ = this.update_in(cx, |this, window, cx| {
                this.earlier = tries.len();
                this.work = None;
                // Newest first. A try asked the flow's description was asked wrong.
                let last = tries.first().map(|run| run.head.asked.trim()).filter(|asked| !asked.is_empty() && *asked != summary.trim());
                if let Some(last) = last
                    && &*this.request.read(cx).value() == crate::flow_runs::runs_view::SAMPLE_REQUEST
                {
                    this.request.update(cx, |request, cx| request.set_value(last.to_owned(), window, cx));
                }
                cx.notify();
            });
        }));
        this
    }

    /// Whether a try is starting or going.
    pub fn running(&self) -> bool {
        self.starting || (self.session.is_some() && !self.finished)
    }

    /// Try it: run the flow on what the box says.
    pub fn start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        let Some(root) = self.cwd.clone() else {
            cx.emit(TryingEvent::Notice("Open a project to try a flow in.".into()));
            return;
        };
        let Some(flock) = AgentStore::read_global(cx).startable().cloned() else {
            cx.emit(TryingEvent::Notice("Agents can't start yet: sign in or add an API key in Settings › AI.".into()));
            return;
        };
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let mut text = self.request.read(cx).value().trim().to_string();
        if text.is_empty() {
            text = crate::flow_runs::runs_view::SAMPLE_REQUEST.to_owned();
        }
        // The flow as it is now, where the run reads it: a change not kept
        // yet (Build with AI's) isn't saved, so the run reads the shown flow
        // from a file of its own.
        let doc = self.doc.read(cx);
        let flow = doc.flow().clone();
        let file = match doc.place().cloned() {
            Some(Place::User(_)) if doc.ai().is_none() => None,
            Some(Place::Project(path)) if doc.ai().is_none() => Some(path),
            _ => {
                let file = agent_dir.join("tries").join(format!("{}.dove-flow", flow.id));
                let written = std::fs::create_dir_all(file.parent().unwrap_or(&agent_dir))
                    .and_then(|()| dove_flow::store::write_atomic(&file, dove_flow::to_json(&flow).as_bytes()));
                if let Err(err) = written {
                    cx.emit(TryingEvent::Notice(format!("The flow couldn't be written for its try: {err}").into()));
                    return;
                }
                Some(file)
            }
        };
        let choice = FlowChoice::TestRun { flow: flow.id.as_str().into(), post: false, file };
        if let Some(Err(err)) = self.doc.update(cx, |doc, cx| doc.flush(cx)) {
            cx.emit(TryingEvent::Notice(format!("The flow isn't saved: {err}").into()));
            return;
        }
        self.discard_copy();
        self.starting = true;
        self.finished = false;
        self.changes = Changes::Unknown;
        self.times.clear();
        self.fed = None;
        let trigger = flow
            .graph
            .nodes
            .iter()
            .find(|node| node.kind.is_trigger())
            .map(|node| (node.id.clone(), matches!(node.kind, NodeKind::OnPrompt)));
        let git = in_repo(&root);
        // Beside the project's task worktrees: the try is one of its tasks
        // ([`crate::tasks`] lists those), on the board and in All tasks.
        let copies = crate::shell::branches::task_trees(&root);
        self.work = Some(cx.spawn(async move |this, cx| {
            // A copy of the whole repository, run in the project's folder in
            // it (a project opened at a subfolder of one).
            let copy = if git {
                let root = root.clone();
                Some(
                    cx.background_executor()
                        .spawn(async move { repo_of(&root).and_then(|(top, inside)| Ok((make_copy(&top, &copies)?, top, inside))) })
                        .await,
                )
            } else {
                None
            };
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                let run_in = match copy {
                    Some(Ok((path, top, inside))) => {
                        this.copy = Some((path.clone(), top));
                        path.join(inside)
                    }
                    Some(Err(err)) => {
                        this.starting = false;
                        cx.emit(TryingEvent::Notice(format!("A copy of the project couldn't be made: {err}").into()));
                        cx.notify();
                        return;
                    }
                    None => root.clone(),
                };
                let session = AgentStore::global(cx).update(cx, |store, cx| store.start_with_flow(&flock, run_in, choice, cx));
                match trigger {
                    Some((node, false)) => {
                        let payload = TriggerPayload { text: text.clone(), ..Default::default() };
                        session.update(cx, |session, cx| session.fire(node.as_str().into(), payload, cx));
                    }
                    _ => session.update(cx, |session, cx| session.prompt(text.clone(), Vec::new(), cx)),
                }
                this._session_subscription = Some(cx.observe(&session, |this, _, cx| this.sync(cx)));
                this.session = Some(session);
                this.starting = false;
                this.tick(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Stop the try (the header's Stop).
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session
            && !self.finished
        {
            session.update(cx, |session, cx| session.cancel(cx));
        }
        self.starting = false;
        self.work = None;
        cx.notify();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let going = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.running()
                    })
                    .unwrap_or(false);
                if !going {
                    let _ = this.update(cx, |this, _| this.ticker = None);
                    return;
                }
            }
        }));
    }

    /// Follow the session's run: node times, the canvas, the end.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else { return };
        let (changes, overlay, states, finished, pulses) = {
            let session = session.read(cx);
            let Some(view) = session.flow() else { return };
            let flow = self.doc.read(cx).flow();
            let graph = &flow.graph;
            let overlay = view.run.as_ref().map(|run| run_view::overlay(run, Some(graph), Instant::now()));
            let states: Vec<(Arc<str>, NodeState)> = view
                .run
                .as_ref()
                .map(|run| run.nodes.iter().map(|(path, node)| (path.clone(), node.state.clone())).collect())
                .unwrap_or_default();
            let finished = view.run.as_ref().is_some_and(|run| run.finished.is_some());
            // What each wire carried ("212 lines"), with how big that was for
            // the node it reached ("212 lines, about 2K tokens", the pin tip's
            // "Last run", 139811).
            let pulses: Vec<(WireId, String)> = view
                .run
                .as_ref()
                .map(|run| {
                    run.pulses
                        .iter()
                        .filter(|pulse| !pulse.wire.contains('/'))
                        .map(|pulse| {
                            let id = WireId::new(pulse.wire.as_ref());
                            let size = graph.wires.iter().find(|wire| wire.id == id).and_then(|wire| {
                                let from = graph.node(&wire.from.node)?;
                                let sub =
                                    session.subagents().iter().rev().find(|sub| sub.node.as_deref() == Some(wire.to.node.as_str()))?;
                                carried_tokens(&sub.task, &geometry::node_title(&flow.swarms, from))
                            });
                            let label = match size {
                                Some(size) if pulse.label.ends_with("line") || pulse.label.ends_with("lines") => {
                                    format!("{}, {size}", pulse.label)
                                }
                                _ => pulse.label.clone(),
                            };
                            (id, label)
                        })
                        .collect()
                })
                .unwrap_or_default();
            (view.changes, overlay, states, finished, pulses)
        };
        let now = Instant::now();
        for (path, state) in states {
            match state {
                NodeState::Running | NodeState::Waiting | NodeState::NeedsYou => {
                    self.times.entry(path).or_insert((now, None));
                }
                NodeState::Done | NodeState::Failed(_) | NodeState::Skipped => {
                    let entry = self.times.entry(path).or_insert((now, None));
                    entry.1.get_or_insert(now);
                }
                NodeState::Idle | NodeState::Queued => {}
            }
        }
        if self.fed != Some(changes) {
            self.fed = Some(changes);
            if let Some(overlay) = overlay {
                self.canvas.update(cx, |canvas, cx| canvas.set_run(overlay, cx));
            }
            let mut more = false;
            for (wire, label) in pulses {
                more |= self.carried.get(&wire) != Some(&label);
                self.carried.insert(wire, label);
            }
            if more {
                let carried = self.carried.clone();
                self.canvas.update(cx, |canvas, cx| canvas.set_carried(carried, cx));
            }
        }
        if finished && !self.finished {
            self.finished = true;
            self.earlier += 1;
            self.look_at_changes(cx);
        }
        cx.notify();
    }

    fn look_at_changes(&mut self, cx: &mut Context<Self>) {
        let Some((copy, _)) = self.copy.clone() else {
            self.changes = Changes::None;
            return;
        };
        self.work = Some(cx.spawn(async move |this, cx| {
            let patch = cx.background_executor().spawn(async move { copy_patch(&copy) }).await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                this.changes = match patch {
                    Ok(Some(patch)) => Changes::Some(changed_files(&patch)),
                    Ok(None) => {
                        this.discard_copy();
                        Changes::None
                    }
                    Err(err) => {
                        cx.emit(TryingEvent::Notice(format!("What the try changed can't be read: {err}").into()));
                        Changes::None
                    }
                };
                cx.notify();
            });
        }));
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let Some(keep) = self.keep_task(cx) else { return };
        self.work = Some(cx.spawn(async move |this, cx| {
            let kept = keep.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                match kept {
                    Ok(()) => this.kept(),
                    // The copy stays, so Keep can be pressed again.
                    Err(err) => cx.emit(TryingEvent::Notice(format!("The changes couldn't be applied: {err}").into())),
                }
                cx.notify();
            });
        }));
    }

    /// Apply the copy's changes to the project, off the UI thread. The copy
    /// goes once they're in, and stays when they can't be applied.
    pub fn keep_task(&self, cx: &App) -> Option<Task<Result<(), String>>> {
        let (copy, root) = self.copy.clone()?;
        Some(cx.background_executor().spawn(async move {
            keep_copy(&root, &copy)?;
            dove_git::worktree::remove(&root, &copy);
            Ok(())
        }))
    }

    /// [`Self::keep_task`] put the changes in the project.
    pub fn kept(&mut self) {
        self.copy = None;
        self.changes = Changes::Kept;
    }

    /// How many files the try changed in its copy, while they're neither
    /// kept nor thrown away.
    pub fn unkept(&self) -> Option<usize> {
        match self.changes {
            Changes::Some(files) if self.copy.is_some() => Some(files),
            _ => None,
        }
    }

    fn throw_away(&mut self, cx: &mut Context<Self>) {
        self.discard_copy();
        self.changes = Changes::Thrown;
        cx.notify();
    }

    /// Remove the copy (off the UI thread).
    fn discard_copy(&mut self) {
        if let Some((copy, root)) = self.copy.take() {
            std::thread::spawn(move || dove_git::worktree::remove(&root, &copy));
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.discard_copy();
        cx.emit(TryingEvent::Close);
    }

    fn took(&self, path: &str) -> Option<String> {
        let (start, end) = self.times.get(path)?;
        Some(ui::took(end.unwrap_or_else(Instant::now).duration_since(*start).as_secs()))
    }

    /// The right panel for `node` while trying: "Reverser · this run".
    pub fn node_panel(&self, node: &Node, flow: &Flow, t: &Tokens, cx: &App) -> Option<AnyElement> {
        let session = self.session.as_ref()?.read(cx);
        let path = node.id.as_str();
        let sub = session.subagents().iter().rev().find(|sub| sub.node.as_deref() == Some(path));
        let state = shown_state(
            session,
            path,
            session
                .flow()
                .and_then(|view| view.run.as_ref())
                .and_then(|run| run.nodes.get(path))
                .map(|node| node.state.clone())
                .unwrap_or(NodeState::Queued),
        );
        let name = geometry::node_title(&flow.swarms, node);
        let color = hue(geometry::node_color(node), t);
        let selector = sub.and_then(|sub| sub.model.as_deref().map(str::to_owned)).or_else(|| models::node_model(&node.kind));
        let (model, logo) = selector.as_deref().map(models::label).unwrap_or_default();
        let word = match &state {
            NodeState::Running => "writing",
            NodeState::Waiting => "waiting for its inputs",
            NodeState::NeedsYou => "needs you",
            NodeState::Done => "done",
            NodeState::Failed(_) => "failed",
            NodeState::Skipped => "skipped",
            NodeState::Idle | NodeState::Queued => "not reached yet",
        };
        let mut sub_line = vec![model.clone(), word.to_owned()];
        sub_line.retain(|part| !part.is_empty());
        if let Some(took) = self.took(path) {
            sub_line.push(took);
        }
        let live = matches!(state, NodeState::Running);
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
                    .size(px(30.))
                    .rounded(px(8.))
                    .bg(with_alpha(color, 0x2e))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(node_icon(node)).size(px(14.)).text_color(color)),
            )
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(format!("{name} · this run")),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .when(logo.is_some() || !model.is_empty(), |row| {
                                row.child(super::node_card::model_glyph(logo, 12., if live { t.blue } else { t.text_muted }))
                            })
                            .child(
                                div().text_size(px(11.5)).text_color(if live { t.blue } else { t.text_muted }).child(sub_line.join(" · ")),
                            ),
                    ),
            );
        let mut panel = v_flex().w_full().child(head);
        // What it got.
        if let Some(sub) = sub {
            let tokens_in = sub.task.chars().count() / 4;
            let agent = node.kind.agent();
            let only = agent.is_some_and(|agent| agent.no_project_files && !agent.sees_conversation);
            let amount = if tokens_in >= 1000 { format!("{:.1}K tokens", tokens_in as f64 / 1000.) } else { format!("{tokens_in} tokens") };
            // What reached its inputs, each under its "pseudocode · from Analyst"
            // heading; a node without inputs shows the start of its task.
            let shown = sub.task.split_once("# Inputs").map_or(sub.task.as_str(), |(_, inputs)| inputs);
            let mut lines: Vec<(bool, &str)> = shown
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.strip_prefix("## ").map_or((false, line), |heading| (true, heading)))
                .collect();
            let more = lines.len() > 6;
            lines.truncate(6);
            panel = panel.child(
                ui::section("What it got", Some(ui::muted(if only { format!("{amount} · nothing else") } else { amount }, t)), t).child(
                    v_flex()
                        .w_full()
                        .gap(px(2.))
                        .px(px(10.))
                        .py(px(8.))
                        .rounded(px(7.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .children(lines.into_iter().map(|(heading, line)| {
                            div()
                                .text_size(px(10.5))
                                .truncate()
                                .when(heading, |line| line.font_weight(FontWeight::MEDIUM).text_color(t.blue))
                                .when(!heading, |line| line.font_family(t.mono_font.clone()).text_color(t.text))
                                .child(line.to_owned())
                        }))
                        .when(more, |block| {
                            block.child(div().font_family(t.mono_font.clone()).text_size(px(10.5)).text_color(t.text_muted).child("…"))
                        }),
                ),
            );
            // Whom it talked to (can ask and can talk wires).
            let asks: Vec<_> = flow
                .graph
                .wires
                .iter()
                .filter(|wire| {
                    (geometry::is_ask(wire) && wire.from.node == node.id)
                        || (geometry::is_talk(wire) && (wire.from.node == node.id || wire.to.node == node.id))
                })
                .collect();
            for ask in asks {
                let is_talk = geometry::is_talk(ask);
                let is_self_talk = is_talk && ask.from.node == ask.to.node;
                let peer_id = if ask.from.node == node.id { &ask.to.node } else { &ask.from.node };
                let Some(asked) = flow.graph.node(peer_id) else { continue };
                let other = geometry::node_title(&flow.swarms, asked);
                let peer_subs: Vec<_> = if is_self_talk {
                    session
                        .subagents()
                        .iter()
                        .filter(|other| other.node.as_deref() == Some(node.id.as_str()) && other.name != sub.name)
                        .collect()
                } else {
                    session.subagents().iter().filter(|other| other.node.as_deref() == Some(asked.id.as_str())).collect()
                };
                // The agent a trigger starts is the session's own lead, not a
                // worker: `Flock` on the bus (`Flock-2`… beside other sessions).
                let entry = !is_self_talk
                    && peer_subs.is_empty()
                    && flow.graph.wires.iter().any(|wire| {
                        wire.kind == WireKind::RunsNext
                            && wire.to.node == asked.id
                            && flow.graph.node(&wire.from.node).is_some_and(|from| from.kind.is_trigger())
                    });
                let lead = entry
                    .then(|| session.messages().iter().flat_map(|message| [&*message.from, &*message.to]).find(|name| is_lead_name(name)))
                    .flatten();
                let peer_names: Vec<&str> = peer_subs.iter().map(|other| other.name.as_str()).chain(lead).collect();
                // Their questions, answers, and peer messages; a finished one's report is "What it handed in".
                let messages: Vec<_> = session
                    .messages()
                    .iter()
                    .filter(|message| {
                        if is_talk {
                            matches!(message.kind, MessageKind::Message | MessageKind::Question | MessageKind::Answer)
                        } else {
                            matches!(message.kind, MessageKind::Question | MessageKind::Answer)
                        }
                    })
                    .filter(|message| {
                        let from_me = &*message.from == sub.name.as_str();
                        let from_peer = peer_names.contains(&&*message.from);
                        let to_me = message.to.split(", ").any(|to| to == sub.name.as_str());
                        let to_peer = peer_names.iter().any(|name| message.to.split(", ").any(|to| to == *name));
                        (from_me && to_peer) || (from_peer && to_me)
                    })
                    .collect();
                let mut section = if is_talk {
                    let heading = if is_self_talk { "Copies talked".to_owned() } else { format!("Talked with {other}") };
                    ui::section(heading, None, t)
                } else {
                    let asked_count = messages
                        .iter()
                        .filter(|message| &*message.from == sub.name.as_str() && message.kind == MessageKind::Question)
                        .count();
                    let max = ask.ask.as_ref().map_or(3, |ask| ask.max);
                    ui::section(format!("Talked to {other}"), Some(ui::muted(format!("{asked_count} of up to {max}"), t)), t)
                };
                if messages.is_empty() {
                    section = section.child(div().text_size(px(12.)).text_color(t.text_muted).child("Not yet."));
                }
                for message in messages.iter().rev().take(6).rev() {
                    let mine = &*message.from == sub.name.as_str();
                    let speaker = peer_subs.iter().find(|other| other.name.as_str() == &*message.from).copied();
                    let who = if mine {
                        name.clone()
                    } else if is_self_talk {
                        format!(
                            "{}{}",
                            message.from,
                            speaker
                                .and_then(|other| other.model.as_deref())
                                .map(|model| format!(" · {}", models::label(model).0))
                                .unwrap_or_default()
                        )
                    } else {
                        format!(
                            "{other}{}",
                            speaker
                                .and_then(|other| other.model.as_deref())
                                .map(|model| format!(" · {}", models::label(model).0))
                                .unwrap_or_default()
                        )
                    };
                    let dot = if mine { color } else { hue(geometry::node_color(asked), t) };
                    section = section.child(
                        v_flex()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .gap(px(6.))
                                    .child(ui::dot(dot))
                                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(who)),
                            )
                            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(message.body.clone())),
                    );
                }
                panel = panel.child(section);
            }
            // What it's doing; once it handed its result in (its last tool
            // was `yield`, even before its node is marked done), what it
            // handed in. A loop's earlier round may have handed one in too.
            let yielded = sub.activity.as_deref() == Some("yield");
            let handed = (!live || yielded)
                .then(|| session.messages().iter().rev().find(|message| message.kind == MessageKind::Result && *message.from == *sub.name))
                .flatten()
                .map(|message| report_output(&message.body).to_owned());
            let (title, doing) = match handed {
                Some(report) => ("What it handed in", report),
                // The hand-in tool's own name means nothing to a user.
                None => (
                    "What it's writing",
                    sub.activity
                        .clone()
                        .filter(|_| !yielded)
                        .unwrap_or_else(|| if live { "Thinking…".to_owned() } else { word.to_owned() }),
                ),
            };
            panel = panel.child(
                ui::section(title, live.then(|| crate::kit::spinner(13., t.blue).into_any_element()), t)
                    .border_b_0()
                    .child(div().text_size(px(12.)).line_height(px(18.)).text_color(t.text).child(doing)),
            );
        } else {
            // No agent of its own: the task's own agent (the lead) does it, in the task's chat.
            let text = match &state {
                NodeState::Failed(why) => format!("It failed: {why}"),
                NodeState::Done => "Done.".to_owned(),
                NodeState::Skipped => "Skipped.".to_owned(),
                NodeState::NeedsYou => "It's waiting for you: answer it in the task's chat.".to_owned(),
                NodeState::Waiting => "It waits for its inputs.".to_owned(),
                NodeState::Running => "The task's own agent does this step, in the task's chat.".to_owned(),
                NodeState::Idle | NodeState::Queued => "It hasn't started yet.".to_owned(),
            };
            panel = panel
                .child(ui::section("This run", None, t).border_b_0().child(div().text_size(px(12.)).text_color(t.text_muted).child(text)));
        }
        Some(panel.into_any_element())
    }

    #[cfg(automation)]
    pub fn automation_state(&self, _: &App) -> serde_json::Value {
        serde_json::json!({
            "running": self.running(),
            "finished": self.finished,
            "copy": self.copy.as_ref().map(|(copy, _)| copy.display().to_string()),
            "changes": format!("{:?}", self.changes),
            "times": self.times.keys().map(|path| path.to_string()).collect::<Vec<_>>(),
        })
    }
}

impl Render for Trying {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let selected = doc.selection().single_node().cloned();
        let order = run_order(&flow.graph);
        let session = self.session.as_ref().map(|session| session.read(cx));
        let run = session.and_then(|session| session.flow()).and_then(|view| view.run.clone());
        let state_of = |id: &NodeId| {
            let state = run.as_ref().and_then(|run| run.nodes.get(id.as_str())).map(|node| node.state.clone())?;
            Some(match session {
                Some(session) => shown_state(session, id.as_str(), state),
                None => state,
            })
        };
        let rows: Vec<&Node> = order.iter().filter_map(|id| flow.graph.node(id)).filter(|node| !node.kind.is_trigger()).collect();
        let at = rows
            .iter()
            .position(|node| matches!(state_of(&node.id), Some(NodeState::Running | NodeState::NeedsYou | NodeState::Waiting)))
            .map(|ix| ix + 1);
        let count = flow.graph.nodes.len();
        let progress = match (at, self.running(), self.finished) {
            (_, _, true) => "done".to_owned(),
            (Some(at), _, _) => format!("node {at} of {count}"),
            (None, true, _) => "starting".to_owned(),
            (None, false, _) => String::new(),
        };
        let mut steps = v_flex().w_full().gap(px(1.)).child(ui::caps("THIS RUN", &t)).child(div().h(px(4.)));
        for (ix, node) in rows.iter().enumerate() {
            let state = state_of(&node.id);
            let reached = !matches!(state, None | Some(NodeState::Idle | NodeState::Queued));
            let icon: AnyElement = match &state {
                Some(NodeState::Done) => Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green).into_any_element(),
                Some(NodeState::Running | NodeState::Waiting) => crate::kit::spinner(13., t.blue).into_any_element(),
                Some(NodeState::NeedsYou) => Icon::new(IconName::CircleAlert).size(px(13.)).text_color(t.yellow).into_any_element(),
                Some(NodeState::Failed(_)) => Icon::new(IconName::CircleX).size(px(13.)).text_color(t.red).into_any_element(),
                _ => div().size(px(6.)).rounded_full().bg(t.surface_step(0.18)).into_any_element(),
            };
            let spend = run.as_ref().and_then(|run| run.nodes.get(node.id.as_str())).map(|node| node.spend_usd).filter(|spend| *spend > 0.);
            let id = node.id.clone();
            let doc = self.doc.clone();
            steps = steps.child(
                h_flex()
                    .id(("flow-try-row", ix))
                    .w_full()
                    .h(px(27.))
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(selected.as_ref() == Some(&node.id), |row| row.bg(with_alpha(t.blue, 0x1a)))
                    .child(div().flex_none().size(px(14.)).flex().items_center().justify_center().child(icon))
                    .child(ui::dot(hue(geometry::node_color(node), &t)))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(if reached { t.text } else { t.text_muted })
                            .child(geometry::node_title(&flow.swarms, node)),
                    )
                    .child(div().flex_1())
                    .children(self.took(node.id.as_str()).map(|took| div().text_size(px(11.5)).text_color(t.text_muted).child(took)))
                    .child(
                        div()
                            .w(px(40.))
                            .flex()
                            .justify_end()
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .children(spend.map(ui::money)),
                    )
                    .on_click(move |_, _, cx| doc.update(cx, |doc, cx| doc.select(Selection::node(id.clone()), cx))),
            );
        }
        let spent = run.as_ref().map_or(0., |run| run.spent_usd);
        let total = h_flex()
            .w_full()
            .pt(px(8.))
            .px(px(8.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(div().text_size(px(12.5)).text_color(t.text).child(format!("{} so far", ui::money(spent))))
            .child(div().flex_1())
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("about {}", ui::money(models::run_cost(flow)))));
        let note = if self.cwd.as_deref().is_some_and(in_repo) {
            "Runs on a copy of your files. Nothing changes until you keep it."
        } else {
            "Runs in your project's folder: it isn't a git repository, so there's no copy to run on."
        };
        let outcome: Option<AnyElement> = match (&self.changes, self.finished) {
            (Changes::Some(files), true) => Some(
                v_flex()
                    .gap(px(7.))
                    .child(div().text_size(px(12.5)).text_color(t.text).child(if *files == 1 {
                        "It changed 1 file in its copy.".to_owned()
                    } else {
                        format!("It changed {files} files in its copy.")
                    }))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(
                                ui::outline("flow-try-throw", "Throw away", None, &t)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.throw_away(cx))),
                            )
                            .child(div().flex_1())
                            .child(
                                ui::white("flow-try-keep", "Keep the changes", None, &t)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.keep(cx))),
                            ),
                    )
                    .into_any_element(),
            ),
            (Changes::None, true) => {
                Some(div().text_size(px(12.)).text_color(t.text_muted).child("It changed no files.").into_any_element())
            }
            (Changes::Kept, _) => {
                Some(div().text_size(px(12.)).text_color(t.green).child("Its changes are in your project now.").into_any_element())
            }
            (Changes::Thrown, _) => {
                Some(div().text_size(px(12.)).text_color(t.text_muted).child("Its changes were thrown away.").into_any_element())
            }
            _ => None,
        };
        let earlier = self.earlier;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(ui::TABS_H))
                    .px(px(14.))
                    .gap(px(8.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(Icon::new(IconName::Play).size(px(15.)).text_color(t.blue))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Trying the flow"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(progress))
                    .when(!self.running(), |head| {
                        head.child(
                            div()
                                .id("flow-try-close")
                                .cursor_pointer()
                                .child(Icon::new(IconName::X).size(px(15.)).text_color(t.text_muted))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
                        )
                    }),
            )
            .child(
                v_flex()
                    .id("flow-try-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(12.))
                    .pt(px(14.))
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Try it with"),
                            )
                            // The textarea pads its words itself (12 across, 8 down): the box adds
                            // nothing across and 1 down, about the design's 10.
                            .child(
                                div()
                                    .w_full()
                                    .py(px(1.))
                                    .rounded(px(8.))
                                    .bg(t.input_bg)
                                    .border_1()
                                    .border_color(t.border_default)
                                    .child(Textarea::new(&self.request).appearance(false).text_size(px(12.5))),
                            )
                            .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(note)),
                    )
                    .child(steps)
                    .child(total)
                    .children(outcome),
            )
            .child(
                h_flex()
                    .id("flow-try-earlier")
                    .flex_none()
                    .w_full()
                    .px(px(12.))
                    .py(px(12.))
                    .gap(px(6.))
                    .cursor_pointer()
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Earlier tries"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(earlier.to_string()))
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(TryingEvent::Earlier))),
            )
    }
}

impl Drop for Trying {
    fn drop(&mut self) {
        self.discard_copy();
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_flow::model::{PortId, PortRef, Wire, WireId};

    use super::*;

    #[test]
    fn a_run_reaches_nodes_along_its_wires_and_not_back_up_a_loop() {
        let node = |id: &str, kind: NodeKind| Node::new(NodeId::new(id), [0., 0.], kind);
        let wire = |id: &str, from: &str, to: &str, retry: Option<u8>| {
            let mut wire = Wire::new(
                WireId::new(id),
                WireKind::RunsNext,
                PortRef { node: NodeId::new(from), port: PortId::new("then") },
                PortRef { node: NodeId::new(to), port: PortId::new("start") },
            );
            wire.retry = retry;
            wire
        };
        let graph = Graph {
            nodes: vec![
                node("report", NodeKind::OnPrompt),
                node("b", NodeKind::RunTests { title: "Run tests".into(), filter: None, command: None }),
                node("start", NodeKind::OnPrompt),
                node("a", NodeKind::Build { title: "Build".into(), check_only: false }),
            ],
            wires: vec![wire("w1", "start", "a", None), wire("w2", "a", "b", None), wire("w3", "b", "a", Some(2))],
            comments: Vec::new(),
        };
        let order: Vec<String> = run_order(&graph).into_iter().map(|id| id.to_string()).collect();
        assert_eq!(order, ["report", "start", "a", "b"]);
    }

    #[test]
    fn a_patch_counts_its_files() {
        assert_eq!(changed_files(b"diff --git a/x b/x\n+1\ndiff --git a/y b/y\n"), 2);
        assert_eq!(changed_files(b""), 0);
    }

    #[test]
    fn a_report_shows_its_output_without_the_envelope() {
        let report = "<task_result from=\"Reverser1\" status=\"done\">\n<output>\nAn FNV-style checksum.\n</output>\n</task_result>";
        assert_eq!(report_output(report), "An FNV-style checksum.");
        assert_eq!(report_output(" plain "), "plain");
    }

    #[test]
    fn what_a_wire_carried_is_sized_from_its_own_section_of_the_inputs() {
        let task = format!("Explain it.\n\n# Inputs\n\n## pseudocode · from Analyst\n{}\n\n## Notes\nshort\n", "x".repeat(8000));
        assert_eq!(carried_tokens(&task, "Analyst").as_deref(), Some("about 2K tokens"));
        assert_eq!(carried_tokens(&task, "Notes").as_deref(), Some("about 2 tokens"));
        assert_eq!(carried_tokens(&task, "Coder"), None);
        assert_eq!(carried_tokens("no inputs here", "Analyst"), None);
    }

    /// A repository of its own under the temp folder, with `a.rs` committed.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-try-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        let lines: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        std::fs::write(dir.join("a.rs"), lines).unwrap();
        for args in [&["init", "-q"][..], &["add", "-A"], &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "start"]] {
            assert!(git(&dir, args).unwrap().status.success(), "git {args:?}");
        }
        dir
    }

    #[test]
    fn a_project_in_a_subfolder_tries_on_a_copy_of_its_repository() {
        let dir = repo("subfolder");
        assert!(in_repo(&dir.join("app")));
        let (top, inside) = repo_of(&dir.join("app")).unwrap();
        assert_eq!(top.canonicalize().unwrap(), dir.canonicalize().unwrap());
        assert_eq!(inside, PathBuf::from("app/"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeping_a_try_takes_a_file_with_your_unstaged_edits() {
        let dir = repo("keep");
        let copy = make_copy(&dir, &dir.with_extension("copies")).unwrap();
        let theirs = std::fs::read_to_string(copy.join("a.rs")).unwrap().replace("line 20", "line 20, by the try");
        std::fs::write(copy.join("a.rs"), theirs).unwrap();
        let yours = std::fs::read_to_string(dir.join("a.rs")).unwrap().replace("line 1\n", "line 1, yours\n");
        std::fs::write(dir.join("a.rs"), yours).unwrap();
        keep_copy(&dir, &copy).unwrap();
        let kept = std::fs::read_to_string(dir.join("a.rs")).unwrap();
        assert!(kept.contains("line 1, yours") && kept.contains("line 20, by the try"), "{kept}");
        dove_git::worktree::remove(&dir, &copy);
        let _ = std::fs::remove_dir_all(dir.with_extension("copies"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
