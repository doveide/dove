//! Build with AI (137464): the left panel's chat about the flow. What you
//! ask goes to a model with the flow as it is (and the nodes you selected);
//! the model answers with a sentence and the whole changed flow, which goes
//! on the canvas at once as AI's change (dashed purple, "added by AI") and
//! waits for Keep or Undo; the answer lists what changed and what a run
//! costs more or less.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use dove_flow::{
    Flow,
    ai_session::{self, AiTurnOutcome},
    answer::{self, Known, KnownModel},
    diff::{self, Mark},
    layout,
    model::{Builtin, Node, NodeId, PortId, PortRef, SwarmId, Wire, WireId, WireKind},
    verify::{VerifyPolicy, repair_ops, verify_flow},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{doc::FlowDoc, geometry, models, palette, ui};
use crate::theme::{tokens, with_alpha};

/// The roles whose models build flows, in order.
const ROLE: &str = "worker,lead";
/// Room for an answer: a whole flow, written out (the one-shot actions'
/// 4096 tokens cut a three-agent flow off before its end).
const MAX_TOKENS: u32 = 32_000;

#[derive(Clone, Debug)]
pub enum AiEvent {
    Notice(SharedString),
    /// Keep on a flow not saved yet: Save flow.
    SaveFlow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// On the canvas, waiting for Keep or Undo.
    Waiting,
    Kept,
    Undone,
    /// A later answer changed the flow again: its Keep or Undo covers this.
    Folded,
}

#[derive(Clone, Debug)]
enum Turn {
    You(String),
    /// `note`: what the flow on the canvas still gets wrong.
    Answer {
        text: String,
        changes: Vec<(Mark, String)>,
        cost: Option<String>,
        fate: Fate,
        note: Option<String>,
        verification_note: Option<String>,
        verified_safe: bool,
        has_repairs: bool,
    },
    /// The model answered without a flow that reads, or not at all.
    Failed(String),
}

pub struct AiPanel {
    doc: Entity<FlowDoc>,
    input: Entity<TextareaState>,
    turns: Vec<Turn>,
    asking: Option<Task<()>>,
    /// The project whose MCP servers agents may get.
    cwd: Option<PathBuf>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AiEvent> for AiPanel {}

/// What the model is told: how to answer, each node kind as a new node of
/// it with its pins, what an agent's tools are, your models and MCP servers
/// (`known`), and the wires.
pub fn system_prompt(flow: &Flow, known: &Known) -> String {
    let mut kinds = String::new();
    for item in palette::ITEMS {
        let Some(kind) = palette::new_kind(item.id) else { continue };
        let ports = dove_flow::ports::ports(&kind, &flow.swarms);
        let pins = |dir: dove_flow::ports::PortDir| {
            ports.iter().filter(|port| port.dir == dir).map(|port| port.id.to_string()).collect::<Vec<_>>().join(", ")
        };
        let node = Node::new(NodeId::new("n9"), [0., 0.], kind);
        let hint = if item.hint.is_empty() { String::new() } else { format!(" ({})", item.hint) };
        kinds.push_str(&format!(
            "- {}{hint}: {}\n  pins in: {}; out: {}\n",
            item.label,
            serde_json::to_string(&node).unwrap_or_default(),
            pins(dove_flow::ports::PortDir::In),
            pins(dove_flow::ports::PortDir::Out),
        ));
    }
    let builtins: Vec<String> = Builtin::ALL
        .iter()
        .map(|builtin| {
            format!(
                "{} ({})",
                serde_json::to_value(builtin).ok().and_then(|name| name.as_str().map(str::to_owned)).unwrap_or_default(),
                builtin.gives()
            )
        })
        .collect();
    let wire = Wire::new(
        WireId::new("w1"),
        WireKind::RunsNext,
        PortRef { node: NodeId::new("n1"), port: PortId::new("then") },
        PortRef { node: NodeId::new("n2"), port: PortId::new("start") },
    );
    format!(
        "You edit Dove flows: graphs of nodes (agents, checks, commands, triggers) joined by wires, saved as JSON. \
You get the flow as it is and what the user wants. Answer with one or two plain sentences saying what you built or changed, \
naming nodes by their names, never by their ids, \
then the whole new flow as JSON in one ```json code block, nothing after it. Write it the way you get it, one line per node and wire; \
fields at their defaults may be left out. Keep every node and wire you don't change exactly as it is \
(same ids, places and fields); give new nodes and wires new ids; place new nodes on a 40px grid near the nodes they connect to, \
left to right in the order they run.\n\n\
Nodes, each kind as a new node of it (a node is one flat object: its id, its place \"at\", \"kind\", an optional \"name\", and its kind's fields):\n{kinds}\n\
An agent's \"role\" is its name. Always write clear, concrete \"instructions\" for every agent (never leave \"instructions\" empty). \
Its \"tools\": \"builtin\" lists what it gets besides reading and searching the project: {}; give agents that write code or run commands \
[\"editFiles\", \"terminal\"], and leave \"builtin\" empty only for read-only planners, reviewers, or coordinating TeamLeads that delegate coding. \
For multiple parallel workers doing the same role, prefer one Agent with \"limits\": {{\"copies\": N, \"ownWorktree\": true}} over duplicating N identical nodes; always set \"ownWorktree\": true whenever parallel agents have \"editFiles\". \
\"mcp\" is \"all\" (every MCP server) or per server, as below. \"noProjectFiles\": true leaves it without the project's files: \
it sees only what it is given.\n\n\
{}\n\
A wire: {}\n\
Wire kinds: runsNext (then → start/check, what runs next), results (a data pin → inputs, what it gets), handsWorkTo (hands → task, \
a lead or agent delegating work to another agent; add \"ask\": {{\"purpose\", \"max\", \"bothWays\"}} for on-demand delegation and set \"max\" >= target's limits.copies), \
canTalk (talk → talk, peer messaging between two agents, or a self-loop so an agent's own copies can message each other). \
When a node should run after multiple parallel branches finish (for example a Reviewer after Worker A and Worker B), \
fork those branches from one \"then\" pin or a Parallel node and wire runsNext from EVERY branch's \"then\" port to that node's \"start\" port (it waits for all incoming forked branches, not branches behind \"can ask\"). \
A wire back to an earlier node is a loop: give it \"retry\": the most times it goes back.\n\
Put an AskMeFirst gate before OpenPullRequest or Commit with push: true when untrusted inputs (PR comments, issues, PRs, web/browser) can reach them.\n\
Agents' \"model\" is a selector from the models above (blank: the parent's); a check asks a model \"question\" and answers yes or no.",
        builtins.join(", "),
        known.describe(),
        serde_json::to_string(&wire).unwrap_or_default(),
    )
}

/// The question: the flow, the nodes selected, and the request.
pub fn user_prompt(flow: &Flow, selected: &[String], request: &str) -> String {
    let mut prompt = format!("The flow:\n```json\n{}\n```\n", answer::compact(flow));
    if !selected.is_empty() {
        prompt.push_str(&format!("\nThe user selected these nodes: {}.\n", selected.join(", ")));
    }
    prompt.push_str(&format!("\nWhat the user wants: {request}"));
    prompt
}

/// What the model can't guess: the models the picker offers, the roles,
/// and `cwd`'s MCP servers with their tools. Blocking (it may connect the
/// servers): call it off the UI thread.
fn known(cwd: Option<&Path>) -> Known {
    let catalog = models::catalog();
    let offered = catalog
        .connected()
        .into_iter()
        .map(|model| KnownModel {
            selector: model.selector.clone(),
            name: models::short_name(&model.name),
            provider: models::provider_name(&model.provider),
        })
        .collect();
    let roles = catalog.roles.iter().map(|(role, selector)| (role.clone(), selector.clone())).collect();
    let servers = cwd.and_then(|cwd| {
        ai_session::cached_mcp_tools(cwd, |dir| {
            dove_agents::native::mcp_tools(dir).ok().map(|servers| {
                servers.into_iter().map(|server| (server.server, server.tools.into_iter().map(|tool| tool.name).collect())).collect()
            })
        })
    });
    Known { models: offered, roles, servers }
}

/// What an answer changed, the way the answer lists it (137464): each new
/// node with its model, the new wires (a loop back named first), the inputs
/// agents gain, what was taken out (a wire moved to a new node isn't), then
/// the edits the shared diff names (a model, a prompt). `model_name` names a
/// model selector ("Opus 5.5").
pub fn summary(before: &Flow, after: &Flow, found: &diff::FlowDiff, model_name: &dyn Fn(&str) -> String) -> Vec<(Mark, String)> {
    let (old, new) = (&before.graph, &after.graph);
    let title = |flow: &Flow, id: &NodeId| {
        flow.graph.node(id).map_or_else(|| id.as_str().to_owned(), |node| geometry::node_title(&flow.swarms, node))
    };
    let mut lines = Vec::new();
    for node in new.nodes.iter().filter(|node| old.node(&node.id).is_none()) {
        let name = geometry::node_title(&after.swarms, node);
        lines.push((
            Mark::Added,
            match models::node_model(&node.kind) {
                Some(model) => format!("{name} node · {}", model_name(&model)),
                None => format!("{name} node"),
            },
        ));
    }
    let same = |a: &Wire, b: &Wire| a.kind == b.kind && a.from == b.from && a.to == b.to;
    let added: Vec<&Wire> = new.wires.iter().filter(|wire| !old.wires.iter().any(|was| same(was, wire))).collect();
    let label = |wire: &Wire| geometry::input_labels(after, new, &[wire]).remove(0);
    if let Some(named) = added.iter().find(|wire| wire.retry.is_some()).or(added.first()) {
        let to = title(after, &named.to.node);
        lines.push((
            Mark::Added,
            match added.len() {
                1 => format!("a wire: {} → {to}", label(named)),
                n => format!("{n} wires, including {} → {to}", label(named)),
            },
        ));
    }
    for wire in
        added.iter().filter(|wire| wire.kind == WireKind::Results && wire.to.port.as_str() == "inputs" && old.node(&wire.to.node).is_some())
    {
        lines.push((Mark::Added, format!("{} gets a {} input", title(after, &wire.to.node), label(wire))));
    }
    for node in old.nodes.iter().filter(|node| new.node(&node.id).is_none()) {
        lines.push((Mark::Removed, format!("{} node", geometry::node_title(&before.swarms, node))));
    }
    let removed = old
        .wires
        .iter()
        .filter(|wire| !new.wires.iter().any(|now| same(wire, now)))
        .filter(|wire| new.node(&wire.from.node).is_some() && new.node(&wire.to.node).is_some())
        .filter(|wire| !added.iter().any(|now| now.from == wire.from))
        .count();
    match removed {
        0 => {}
        1 => lines.push((Mark::Removed, "a wire".to_owned())),
        n => lines.push((Mark::Removed, format!("{n} wires"))),
    }
    lines.extend(found.changes.iter().filter(|change| change.mark == Mark::Changed).map(|change| (change.mark, change.title.clone())));
    lines
}

/// A change's mark as the answer draws it.
fn mark_sign(mark: Mark) -> &'static str {
    match mark {
        Mark::Added => "+",
        Mark::Changed => "~",
        Mark::Removed => "−",
    }
}

/// Format a live formal-verification banner message from a [`dove_flow::verify::ProofReport`].
fn verification_banner(report: &dove_flow::verify::ProofReport, repair_count: usize) -> String {
    if report.is_safe() {
        "✓ Verified safe (V01–V04)".to_owned()
    } else {
        let details = report.violations.iter().take(2).map(|v| format!("[{}] {v}", v.code())).collect::<Vec<_>>().join("; ");
        if repair_count == 0 {
            format!("⚠ {} invariant(s): {details}", report.violations.len())
        } else {
            format!("⚠ {} invariant(s): {details} ({repair_count} deterministic $0 repair ready)", report.violations.len())
        }
    }
}

/// Run a Build-with-AI turn: prefers compact semantic `FlowOp` JSONL (fast,
/// layout-free, port-safe) with a capped retry budget, and falls back to full-flow
/// JSON when `FlowOp` lowering or validation still has faults (e.g. node kinds
/// outside `StepSpec`), always applying height-aware incremental layout and
/// V01–V04 formal safety verification.
fn run_build_turn<E>(
    asked: &Flow,
    known: &Known,
    selected: &[String],
    request: &str,
    model_label: &dyn Fn(&str) -> String,
    mut converse: impl FnMut(&str, &[String]) -> Result<(String, bool), E>,
) -> Result<AiTurnOutcome, E> {
    let outcome = ai_session::run_ai_turn_with_tries(asked, known, selected, request, true, 2, model_label, &mut converse)?;
    if outcome.faults.is_empty() {
        return Ok(outcome);
    }
    let system = system_prompt(asked, known);
    let prompt = user_prompt(asked, selected, request);
    let fallback = answer::build(prompt, asked, known, |turns| converse(&system, turns))?;
    let Some(mut after) = fallback.flow else {
        if outcome.flow.is_some() {
            return Ok(outcome);
        }
        return Ok(AiTurnOutcome {
            text: fallback.text,
            flow: None,
            diff: None,
            highlights: Default::default(),
            verify_report: None,
            repair_ops: Vec::new(),
            verification_note: None,
            faults: fallback.faults,
        });
    };
    if outcome.flow.is_some() && !fallback.faults.is_empty() && fallback.faults.len() > outcome.faults.len() {
        return Ok(outcome);
    }
    let pinned_top: BTreeSet<NodeId> = asked.graph.nodes.iter().map(|n| n.id.clone()).collect();
    let pinned_swarms: BTreeMap<SwarmId, BTreeSet<NodeId>> =
        asked.swarms.iter().map(|(sid, sw)| (sid.clone(), sw.graph.nodes.iter().map(|n| n.id.clone()).collect())).collect();
    layout::layout_incremental(&mut after.graph, &mut after.swarms, &pinned_top, &pinned_swarms);
    let highlights = ai_session::compute_highlights(asked, &after);
    let found = diff::diff(asked, &after, model_label);
    let report = verify_flow(&after, VerifyPolicy::default());
    let repairs = if report.is_safe() { Vec::new() } else { repair_ops(&after, &report) };
    let verification_note = Some(verification_banner(&report, repairs.len()));
    Ok(AiTurnOutcome {
        text: fallback.text,
        flow: Some(after),
        diff: Some(found),
        highlights,
        verify_report: Some(report),
        repair_ops: repairs,
        verification_note,
        faults: fallback.faults,
    })
}

impl AiPanel {
    pub fn new(doc: Entity<FlowDoc>, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5).submit_on_enter(true).placeholder("Describe a change to this flow"));
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this: &mut Self, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send(window, cx);
                }
            }),
            cx.subscribe(&doc, |_, _, event: &super::doc::DocEvent, cx| {
                if matches!(event, super::doc::DocEvent::Changed | super::doc::DocEvent::SelectionChanged) {
                    cx.notify();
                }
            }),
        ];
        Self { doc, input, turns: Vec::new(), asking: None, cwd, _subscriptions: subscriptions }
    }

    /// Put `text` in the box and give it the keys ("Ask AI to change this node").
    pub fn focus_with(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            if !text.is_empty() {
                input.set_value(text.to_owned(), window, cx);
            }
            input.focus(window, cx);
        });
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.ask(text, cx);
    }

    /// Ask the model for `request` against the flow as it is now.
    pub fn ask(&mut self, request: String, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            return;
        }
        let doc = self.doc.read(cx);
        let before = doc.flow().clone();
        let scope_swarm = doc.scope_swarm();
        let selected: Vec<String> = doc
            .selection()
            .nodes
            .iter()
            .filter_map(|id| doc.node(id))
            .map(|node| {
                let title = geometry::node_title(&before.swarms, node);
                match &scope_swarm {
                    Some(sid) => format!("{} (in swarm '{}', {title})", node.id, sid.as_str()),
                    None => format!("{} ({title})", node.id),
                }
            })
            .collect();
        let cwd = self.cwd.clone().or_else(dove_agents::native::agent_dir);
        self.turns.push(Turn::You(request.clone()));
        let asked = before.clone();
        let work = cx.background_executor().spawn(async move {
            let known = known(cwd.as_deref());
            let mut last = String::new();
            let built = run_build_turn(&asked, &known, &selected, &request, &|selector| models::label(selector).0, |system, turns| {
                if let [.., said, again] = turns {
                    log::warn!(
                        "Build with AI: its flow can't be used yet, asking again.\n--- its answer ---\n{said}\n--- sent back ---\n{again}"
                    );
                }
                let reply = dove_agents::native::converse(ROLE, system, turns, MAX_TOKENS)?;
                last.clone_from(&reply.text);
                Ok::<_, anyhow::Error>((reply.text, reply.cut_off))
            });
            if let Ok(outcome) = &built
                && !outcome.faults.is_empty()
            {
                let faults: Vec<&str> = outcome.faults.iter().map(|fault| fault.detail.as_str()).collect();
                log::warn!("Build with AI: its last answer still has faults: {faults:?}\n--- its answer ---\n{last}");
            }
            built
        });
        self.asking = Some(cx.spawn(async move |this, cx| {
            let outcome = work.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = None;
                match outcome {
                    Ok(outcome) => this.answered(outcome, before, cx),
                    Err(err) => this.turns.push(Turn::Failed(format!("The model couldn't answer: {err:#}"))),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn answered(&mut self, outcome: AiTurnOutcome, before: Flow, cx: &mut Context<Self>) {
        let AiTurnOutcome { text, flow, faults, verify_report, repair_ops: initial_repairs, verification_note, .. } = outcome;
        let Some(mut after) = flow else {
            // No flow and nothing wrong: it answered in words (a question).
            let why = (!faults.is_empty() || text.is_empty()).then(|| answer::failure(&faults));
            self.turns.push(Turn::Failed(match why {
                Some(why) if text.is_empty() => why,
                Some(why) => format!("{text}\n\n{why}"),
                None => text,
            }));
            return;
        };
        let note = answer::still(&faults);
        let now = self.doc.read(cx).flow().clone();
        after.id = now.id.clone();
        after.rev = now.rev;
        if after.name.trim().is_empty() {
            after.name = now.name.clone();
        }
        // Edited while it thought: its change goes on top of those edits, or
        // not at all when both changed one thing.
        let merged_concurrent = !super::doc::same_flow(&before, &now);
        let (before, after) = if !merged_concurrent {
            (before, after)
        } else {
            match dove_flow::merge::onto(&before, &now, &after) {
                Some(merged) => (now, merged),
                None => {
                    self.turns.push(Turn::Failed(
                        "While this answer was written, you changed what it changes too, so it wasn't applied. Ask again to build on the flow as it is now.".to_owned(),
                    ));
                    return;
                }
            }
        };
        let (verified_safe, has_repairs, verification_note) = if merged_concurrent {
            let report = verify_flow(&after, VerifyPolicy::default());
            let repairs = if report.is_safe() { Vec::new() } else { repair_ops(&after, &report) };
            let vnote = if report.is_safe() {
                Some("✓ Verified safe (V01–V04)".to_owned())
            } else {
                let details = report.violations.iter().take(2).map(|v| format!("[{}] {v}", v.code())).collect::<Vec<_>>().join("; ");
                Some(if repairs.is_empty() {
                    format!("⚠ {} invariant(s): {details}", report.violations.len())
                } else {
                    format!("⚠ {} invariant(s): {details} ({} deterministic $0 repair ready)", report.violations.len(), repairs.len())
                })
            };
            (report.is_safe(), !repairs.is_empty(), vnote)
        } else {
            (verify_report.as_ref().is_none_or(|r| r.is_safe()), !initial_repairs.is_empty(), verification_note)
        };
        let found = diff::diff(&before, &after, &|selector| models::label(selector).0);
        if found.is_empty() {
            self.turns.push(Turn::Answer {
                text,
                changes: Vec::new(),
                cost: None,
                fate: Fate::Kept,
                note,
                verification_note,
                verified_safe,
                has_repairs: false,
            });
            return;
        }
        let delta = models::run_cost(&after) - models::run_cost(&before);
        let cost =
            (delta.abs() >= 0.005).then(|| format!("about {} {} a run", ui::money(delta.abs()), if delta > 0. { "more" } else { "less" }));
        let mut changes = summary(&before, &after, &found, &|selector| models::label(selector).0);
        if changes.is_empty() {
            changes = found.changes.iter().map(|change| (change.mark, change.title.clone())).collect();
        }
        for turn in &mut self.turns {
            if let Turn::Answer { fate: fate @ Fate::Waiting, .. } = turn {
                *fate = Fate::Folded;
            }
        }
        self.doc.update(cx, |doc, cx| doc.apply_ai(after, cx));
        self.turns.push(Turn::Answer { text, changes, cost, fate: Fate::Waiting, note, verification_note, verified_safe, has_repairs });
    }

    fn make_safe(&mut self, cx: &mut Context<Self>) {
        match self.doc.update(cx, |doc, cx| doc.make_safe(cx)) {
            Ok(note) => {
                let (safe, more_repairs) = {
                    let doc = self.doc.read(cx);
                    (doc.proof().is_safe(), doc.can_make_safe())
                };
                if let Some(Turn::Answer { verification_note, verified_safe, has_repairs, .. }) =
                    self.turns.iter_mut().rev().find(|t| matches!(t, Turn::Answer { fate: Fate::Waiting, .. }))
                {
                    *verification_note = Some(note.clone());
                    *verified_safe = safe;
                    *has_repairs = more_repairs;
                }
                cx.emit(AiEvent::Notice(note.into()));
                cx.notify();
            }
            Err(err) => {
                cx.emit(AiEvent::Notice(err.into()));
            }
        }
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        if let Some(Err(err)) = self.doc.update(cx, |doc, cx| doc.keep_ai(cx)) {
            cx.emit(AiEvent::Notice(format!("Kept, but not saved: {err}").into()));
        }
        let doc = self.doc.read(cx);
        let proof = doc.proof();
        let safe = proof.is_safe();
        let repairs = doc.cached_repairs();
        let banner = verification_banner(proof, repairs.len());
        let has = !repairs.is_empty();
        if doc.place().is_none() {
            cx.emit(AiEvent::SaveFlow);
        }
        for turn in &mut self.turns {
            if let Turn::Answer { fate, verification_note, verified_safe, has_repairs, .. } = turn
                && matches!(fate, Fate::Waiting | Fate::Folded)
            {
                if !(safe && verification_note.as_deref().is_some_and(|n| n.contains("Certified safe"))) {
                    *verification_note = Some(banner.clone());
                }
                *verified_safe = safe;
                *has_repairs = has;
            }
        }
        self.settle(Fate::Kept, cx);
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.doc.update(cx, |doc, cx| doc.undo_ai(cx));
        self.settle(Fate::Undone, cx);
    }

    fn settle(&mut self, to: Fate, cx: &mut Context<Self>) {
        for turn in &mut self.turns {
            if let Turn::Answer { fate, .. } = turn
                && matches!(fate, Fate::Waiting | Fate::Folded)
            {
                *fate = to;
            }
        }
        cx.notify();
    }

    #[cfg(automation)]
    pub fn automation_state(&self) -> serde_json::Value {
        serde_json::json!({
            "turns": self.turns.len(),
            "asking": self.asking.is_some(),
            "last": self.turns.last().map(|turn| match turn {
                Turn::You(text) => serde_json::json!({ "you": text }),
                Turn::Answer { text, changes, cost, fate, note, verification_note, verified_safe, has_repairs } => serde_json::json!({
                    "answer": text,
                    "changes": changes.iter().map(|(_, title)| title).collect::<Vec<_>>(),
                    "cost": cost,
                    "fate": format!("{fate:?}"),
                    "note": note,
                    "verification_note": verification_note,
                    "verified_safe": verified_safe,
                    "has_repairs": has_repairs,
                }),
                Turn::Failed(text) => serde_json::json!({ "failed": text }),
            }),
        })
    }
}

impl Render for AiPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The doc's change may have been kept or undone elsewhere (Ctrl Z).
        if self.doc.read(cx).ai().is_none() && self.turns.iter().any(|turn| matches!(turn, Turn::Answer { fate: Fate::Waiting, .. })) {
            for turn in &mut self.turns {
                if let Turn::Answer { fate: fate @ (Fate::Waiting | Fate::Folded), .. } = turn {
                    *fate = Fate::Undone;
                }
            }
        }
        let mut chat = v_flex().w_full().gap(px(12.)).px(px(12.)).pt(px(14.));
        if self.turns.is_empty() {
            chat = chat.child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_muted)
                    .child("Say what the flow should do, or what to change: \"after the coder, have opus check the diff\". Select nodes first to talk about them."),
            );
        }
        for (ix, turn) in self.turns.iter().enumerate() {
            chat = chat.child(match turn {
                Turn::You(text) => h_flex().w_full().justify_end().child(
                    div()
                        .max_w(relative(0.85))
                        .px(px(11.))
                        .py(px(8.))
                        .rounded(px(11.))
                        .bg(with_alpha(t.blue, 0x29))
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(t.text)
                        .child(text.clone()),
                ),
                Turn::Failed(text) => div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(text.clone()),
                Turn::Answer { text, changes, cost, fate, note, verification_note, verified_safe, has_repairs } => {
                    let mut answer = v_flex()
                        .w_full()
                        .gap(px(7.))
                        .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text.clone()));
                    if !changes.is_empty() && *fate != Fate::Kept {
                        let mut list = v_flex()
                            .w_full()
                            .gap(px(4.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(with_alpha(t.purple, 0x12))
                            .border_1()
                            .border_color(with_alpha(t.purple, 0x4d))
                            .when(*fate == Fate::Undone, |list| list.opacity(0.5));
                        for (mark, title) in changes {
                            let color = match mark {
                                Mark::Added => t.green,
                                Mark::Changed => t.yellow,
                                Mark::Removed => t.red,
                            };
                            list = list.child(
                                h_flex()
                                    .w_full()
                                    .items_start()
                                    .gap(px(7.))
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(8.))
                                            .font_family(t.mono_font.clone())
                                            .text_size(px(12.))
                                            .text_color(color)
                                            .child(mark_sign(*mark)),
                                    )
                                    // Long lines wrap inside the card.
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .line_height(px(16.))
                                            .text_color(t.text_secondary)
                                            .child(title.clone()),
                                    ),
                            );
                        }
                        if let Some(cost) = cost {
                            list = list.child(
                                h_flex()
                                    .w_full()
                                    .gap(px(7.))
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(8.))
                                            .font_family(t.mono_font.clone())
                                            .text_size(px(12.))
                                            .text_color(t.text_muted)
                                            .child("$"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .line_height(px(16.))
                                            .text_color(t.text_secondary)
                                            .child(cost.clone()),
                                    ),
                            );
                        }
                        answer = answer.child(list);
                    }
                    if let Some(note) = note {
                        answer = answer.child(div().text_size(px(12.)).line_height(px(16.)).text_color(t.text_muted).child(note.clone()));
                    }
                    let (live_vnote, live_safe, show_make_safe) = if *fate == Fate::Waiting {
                        let doc = self.doc.read(cx);
                        let proof = doc.proof();
                        let safe = proof.is_safe();
                        let repairs = doc.cached_repairs();
                        let note = if safe && verification_note.as_deref().is_some_and(|n| n.contains("Certified safe")) {
                            verification_note.clone()
                        } else {
                            Some(verification_banner(proof, repairs.len()))
                        };
                        (note, safe, !repairs.is_empty())
                    } else {
                        (verification_note.clone(), *verified_safe, *has_repairs && *fate == Fate::Waiting)
                    };
                    if let Some(vnote) = live_vnote {
                        let color = if live_safe { t.green } else { t.yellow };
                        answer = answer.child(
                            div()
                                .px(px(8.))
                                .py(px(5.))
                                .rounded(px(6.))
                                .bg(with_alpha(color, 0x16))
                                .text_size(px(11.5))
                                .line_height(px(15.5))
                                .text_color(color)
                                .child(vnote),
                        );
                    }
                    answer = answer.child(match fate {
                        Fate::Waiting => h_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(
                                ui::outline(("flow-ai-undo", ix), "Undo", None, &t)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.undo(cx))),
                            )
                            .when(show_make_safe, |row| {
                                row.child(
                                    ui::outline(("flow-ai-make-safe", ix), "Make safe ($0)", Some(IconName::ShieldCheck), &t)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.make_safe(cx))),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                ui::white(("flow-ai-keep", ix), "Keep", None, &t)
                                    .h(px(21.))
                                    .rounded(px(6.))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.keep(cx))),
                            )
                            .into_any_element(),
                        Fate::Kept | Fate::Undone => h_flex()
                            .flex_none()
                            .h(px(22.))
                            .px(px(8.))
                            .gap(px(6.))
                            .rounded(px(6.))
                            .bg(t.surface_subtle)
                            .child(
                                Icon::new(if *fate == Fate::Kept { IconName::Check } else { IconName::Undo2 })
                                    .size(px(14.))
                                    .text_color(if *fate == Fate::Kept { t.green } else { t.text_muted }),
                            )
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if *fate == Fate::Kept {
                                "Kept"
                            } else {
                                "Undone"
                            }))
                            .into_any_element(),
                        Fate::Folded => div().into_any_element(),
                    });
                    answer
                }
            });
        }
        if self.asking.is_some() {
            chat = chat.child(
                h_flex()
                    .gap(px(6.))
                    .child(crate::kit::spinner(13., t.purple))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Building…")),
            );
        }
        let selected = self.doc.read(cx).selection().nodes.len();
        let hint = match selected {
            0 => "or select nodes first".to_owned(),
            1 => "about the selected node".to_owned(),
            n => format!("about the {n} selected nodes"),
        };
        v_flex().size_full().child(div().id("flow-ai-chat").flex_1().min_h_0().overflow_y_scroll().child(chat)).child(
            div().flex_none().p(px(12.)).child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(10.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(t.border_default)
                    .child(Textarea::new(&self.input).appearance(false).px_0().py_0().text_size(px(12.5)))
                    .child(
                        h_flex().w_full().child(div().text_size(px(11.)).text_color(t.text_faint).child(hint)).child(div().flex_1()).child(
                            div()
                                .id("flow-ai-send")
                                .size(px(26.))
                                .rounded(px(7.))
                                .bg(t.primary)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .when(self.asking.is_some(), |button| button.opacity(0.5))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx)))
                                .child(Icon::new(IconName::ArrowUp).size(px(14.)).text_color(t.on_primary)),
                        ),
                    ),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_node_of_every_kind_the_prompt_shows_reads_back() {
        let before = dove_flow::templates::template("blank").expect("the blank template");
        let mut after = before.clone();
        for (index, item) in palette::ITEMS.iter().enumerate() {
            if let Some(kind) = palette::new_kind(item.id) {
                after.graph.nodes.push(Node::new(NodeId::new(format!("k{index}")), [0., 400.], kind));
            }
        }
        let text = format!("Added one of each.\n\n```json\n{}\n```\n", answer::compact(&after));
        let read = answer::read(&text, false, &before, &Known::default());
        assert_eq!(read.text, "Added one of each.");
        assert_eq!(read.flow.map(|flow| flow.graph.nodes.len()), Some(after.graph.nodes.len()), "{:?}", read.faults);
    }

    #[test]
    fn the_model_is_told_your_models_and_mcp_servers() {
        let known = Known {
            models: vec![KnownModel {
                selector: "anthropic/claude-opus-5-5".into(),
                name: "Opus 5.5".into(),
                provider: "Anthropic".into(),
            }],
            roles: vec![("lead".into(), "anthropic/claude-opus-5-5".into())],
            servers: Some(vec![("ida".into(), vec!["decompile".into(), "xrefs_to".into()])]),
        };
        let prompt = system_prompt(&dove_flow::templates::template("blank").expect("the blank template"), &known);
        assert!(prompt.contains("- anthropic/claude-opus-5-5: Opus 5.5 (Anthropic)"), "{prompt}");
        assert!(prompt.contains("- @lead: whatever runs as lead (now Opus 5.5)"), "{prompt}");
        assert!(prompt.contains("- ida: decompile, xrefs_to"), "{prompt}");
        assert!(prompt.contains("editFiles (writing and editing the project's files)"), "{prompt}");
    }

    #[test]
    fn the_model_is_told_every_kind_it_can_add() {
        let flow = dove_flow::templates::template("blank").expect("the blank template");
        let prompt = system_prompt(&flow, &Known::default());
        for item in palette::ITEMS.iter().filter(|item| palette::new_kind(item.id).is_some()) {
            assert!(prompt.contains(item.label), "{} is missing", item.label);
        }
    }

    #[test]
    fn the_model_is_told_every_wire_kind() {
        use dove_flow::model::WireKind;
        // A new kind stops this compiling until it is listed below.
        let listed = |kind: WireKind| match kind {
            WireKind::RunsNext | WireKind::HandsWorkTo | WireKind::Results | WireKind::CanTalk => kind,
        };
        let prompt = system_prompt(&dove_flow::templates::template("blank").expect("the blank template"), &Known::default());
        for kind in [WireKind::RunsNext, WireKind::HandsWorkTo, WireKind::Results, WireKind::CanTalk].map(listed) {
            let name = serde_json::to_value(kind).expect("a wire kind's name");
            let name = name.as_str().expect("a wire kind's name is a string");
            assert!(prompt.contains(&format!("{name} (")), "{name} is missing");
        }
    }

    #[test]
    fn an_added_check_reads_as_its_node_its_wires_and_the_input_it_gives() {
        use dove_flow::model::{Condition, Node, NodeKind};
        let before = dove_flow::gallery::gallery("reverse-a-function").expect("the gallery flow");
        let mut after = before.clone();
        let mut safe = Node::new(
            NodeId::new("safe"),
            [700., 300.],
            NodeKind::Branch {
                condition: Condition::Judge {
                    question: "Is this diff free of unsafe code?".into(),
                    model: "anthropic/claude-opus-5-5".into(),
                },
            },
        );
        safe.name = "Safe?".into();
        after.graph.nodes.push(safe);
        after.graph.wires.retain(|wire| !(wire.from.node.as_str() == "coder" && wire.from.port.as_str() == "then"));
        let wire = |id: &str, kind: WireKind, from: &str, to: &str| {
            let end = |at: &str| {
                let (node, port) = at.split_once('.').unwrap();
                PortRef { node: NodeId::new(node), port: PortId::new(port) }
            };
            Wire::new(WireId::new(id), kind, end(from), end(to))
        };
        let mut back = wire("s4", WireKind::RunsNext, "safe.no", "coder.start");
        back.retry = Some(3);
        after.graph.wires.extend([
            wire("s1", WireKind::RunsNext, "coder.then", "safe.check"),
            wire("s2", WireKind::Results, "coder.result", "safe.value"),
            wire("s3", WireKind::RunsNext, "safe.yes", "report.report"),
            back,
            wire("s5", WireKind::Results, "safe.reason", "coder.inputs"),
        ]);
        let name = |selector: &str| selector.rsplit('/').next().unwrap_or(selector).to_owned();
        let found = diff::diff(&before, &after, &name);
        let lines = summary(&before, &after, &found, &name);
        assert_eq!(
            lines[..3],
            [
                (Mark::Added, "Safe? node · claude-opus-5-5".to_owned()),
                (Mark::Added, "5 wires, including no → Coder".to_owned()),
                (Mark::Added, "Coder gets a reason input".to_owned()),
            ]
        );
        assert!(lines.iter().all(|(mark, _)| *mark != Mark::Removed), "the wire moved onto Safe? isn't taken out: {lines:?}");
    }

    #[test]
    fn system_prompt_accurately_documents_copies_worktrees_and_wire_kinds() {
        let flow = dove_flow::templates::template("blank").expect("blank template");
        let prompt = system_prompt(&flow, &Known::default());
        assert!(prompt.contains("\"copies\""), "should guide models on copies: {prompt}");
        assert!(prompt.contains("\"ownWorktree\": true"), "should guide models on ownWorktree: {prompt}");
        assert!(prompt.contains("handsWorkTo (hands → task"), "should document handsWorkTo ask config: {prompt}");
        assert!(prompt.contains("canTalk (talk → talk, peer messaging"), "should keep canTalk distinct from ask: {prompt}");
    }

    #[test]
    fn run_build_turn_uses_flow_ops_and_falls_back_with_layout_and_verify() {
        let before = dove_flow::templates::template("blank").expect("blank template");
        let trig_id = before.graph.nodes[0].id.as_str().to_owned();
        let known = Known::default();

        // 1. Primary FlowOp path builds, lays out without overlaps, and verifies safe.
        let ops_reply = format!(
            "Added a Coder and Report.\n```jsonl\n{{\"op\":\"build_pipeline\",\"after\":\"{trig_id}\",\"steps\":[{{\"type\":\"agent\",\"id\":\"coder\",\"role\":\"Coder\",\"instructions\":\"Edit code\",\"builtin\":[\"editFiles\",\"terminal\"],\"own_worktree\":true}},{{\"type\":\"report_to_you\",\"id\":\"rep\"}}]}}\n```"
        );
        let outcome = run_build_turn(&before, &known, &[], "add coder and report", &|s| s.to_owned(), |_, _| {
            Ok::<_, String>((ops_reply.clone(), false))
        })
        .expect("FlowOp turn succeeds");
        let after = outcome.flow.expect("flow built");
        assert!(after.graph.node(&NodeId::new("coder")).is_some());
        assert!(outcome.verify_report.as_ref().is_some_and(|r| r.is_safe()));

        // 2. If FlowOp fails, fallback accepts full JSON, runs incremental layout, and verifies V01-V04.
        let mut fallback_flow = before.clone();
        let mut a = Node::new(
            NodeId::new("worker1"),
            before.graph.nodes[0].at, // intentionally overlapping trigger to prove incremental layout fixes it
            dove_flow::model::NodeKind::Agent(dove_flow::model::AgentNode {
                role: "Worker".into(),
                instructions: "Work".into(),
                ..Default::default()
            }),
        );
        a.name = String::new();
        fallback_flow.graph.nodes.push(a);
        fallback_flow.graph.wires.push(Wire::new(
            WireId::new("wf1"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new(&trig_id), port: PortId::new("then") },
            PortRef { node: NodeId::new("worker1"), port: PortId::new("start") },
        ));
        let json_reply = format!("Added Worker.\n```json\n{}\n```", answer::compact(&fallback_flow));
        let mut calls = 0usize;
        let fallback_out = run_build_turn(&before, &known, &[], "add worker", &|s| s.to_owned(), |system, _| {
            calls += 1;
            if system.contains("FlowOp") {
                Ok::<_, String>(("Broken.\n```jsonl\n{\"op\":\"unknown_op\"}\n```".to_owned(), false))
            } else {
                Ok::<_, String>((json_reply.clone(), false))
            }
        })
        .expect("fallback turn succeeds");
        let built = fallback_out.flow.expect("fallback built flow");
        let trig_at = built.graph.node(&NodeId::new(&trig_id)).unwrap().at;
        let worker_at = built.graph.node(&NodeId::new("worker1")).unwrap().at;
        assert_eq!(trig_at, before.graph.nodes[0].at, "pinned trigger keeps its position");
        assert_ne!(worker_at, trig_at, "newly added overlapping node was moved cleanly off trigger");
        assert!(fallback_out.verify_report.as_ref().is_some_and(|r| r.is_safe()));
        assert!(calls >= 2);
    }
}
