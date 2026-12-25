//! GPUI-free AI Flow Authoring Session Controller (`ai_session`).
//!
//! Decouples every stateful AI Flow Editor workflow—`FlowOp` JSONL vs. raw JSON editing,
//! incremental diff highlights (both added AND surgically modified nodes/wires), swarm
//! scope preservation, formal invariant verification (`V01–V04`), 1-click `$0` deterministic
//! repair (`make_safe`), and TTL-cached MCP tool discovery—from any specific UI framework.
//!
//! Any frontend (GPUI, a custom wgpu/egui/web renderer, or CLI) binds its buttons directly
//! to [`AiSession`] with zero business logic in UI code.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    Flow, NodeId, NodeKind, SwarmId, WireId,
    answer::{self, Answer, Known},
    diff::{self, FlowDiff},
    ops::{self, FlowOp},
    validate::{self, Severity},
    verify::{ProofReport, VerifyPolicy, repair_ops, verify_flow},
};

/// TTL-cached MCP server tool discovery (prevents synchronous MCP re-probing per prompt).
pub type McpServerList = Vec<(String, Vec<String>)>;

static MCP_CACHE: LazyLock<Mutex<HashMap<PathBuf, (Instant, McpServerList)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const MCP_CACHE_TTL: Duration = Duration::from_secs(60);

/// Probe MCP tools for `cwd` through `probe_fn`, caching non-error results for 60s per workspace.
pub fn cached_mcp_tools(cwd: &Path, probe_fn: impl FnOnce(&Path) -> Option<McpServerList>) -> Option<McpServerList> {
    let key = cwd.to_path_buf();
    if let Ok(cache) = MCP_CACHE.lock()
        && let Some((at, list)) = cache.get(&key)
        && at.elapsed() < MCP_CACHE_TTL
    {
        return Some(list.clone());
    }
    let fresh = probe_fn(cwd)?;
    if let Ok(mut cache) = MCP_CACHE.lock() {
        cache.insert(key, (Instant::now(), fresh.clone()));
    }
    Some(fresh)
}

/// Clear cached MCP tool discovery for `cwd` (or all workspaces when `None`).
pub fn invalidate_mcp_cache(cwd: Option<&Path>) {
    if let Ok(mut cache) = MCP_CACHE.lock() {
        match cwd {
            Some(path) => {
                cache.remove(path);
            }
            None => cache.clear(),
        }
    }
}

/// Which nodes and wires should be highlighted on the canvas after an AI edit or repair
/// (scoped by `(Option<SwarmId>, id)` so cross-scope ID collisions never bleed highlights).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiHighlights {
    pub added_nodes: BTreeSet<(Option<SwarmId>, NodeId)>,
    pub modified_nodes: BTreeSet<(Option<SwarmId>, NodeId)>,
    pub added_wires: BTreeSet<(Option<SwarmId>, WireId)>,
    pub modified_wires: BTreeSet<(Option<SwarmId>, WireId)>,
}

impl AiHighlights {
    pub fn all_nodes(&self) -> BTreeSet<(Option<SwarmId>, NodeId)> {
        self.added_nodes.union(&self.modified_nodes).cloned().collect()
    }

    pub fn all_wires(&self) -> BTreeSet<(Option<SwarmId>, WireId)> {
        self.added_wires.union(&self.modified_wires).cloned().collect()
    }

    pub fn nodes_in(&self, scope: Option<&SwarmId>) -> BTreeSet<NodeId> {
        self.added_nodes.iter().chain(&self.modified_nodes).filter(|(s, _)| s.as_ref() == scope).map(|(_, id)| id.clone()).collect()
    }

    pub fn wires_in(&self, scope: Option<&SwarmId>) -> BTreeSet<WireId> {
        self.added_wires.iter().chain(&self.modified_wires).filter(|(s, _)| s.as_ref() == scope).map(|(_, id)| id.clone()).collect()
    }
}

/// Compute exact canvas diff highlights between `before` and `after` across top-level
/// and all swarm graphs (scoped by swarm ID, ignoring `[x, y]` coordinate jitter).
pub fn compute_highlights(before: &Flow, after: &Flow) -> AiHighlights {
    fn collect_nodes(flow: &Flow) -> HashMap<(Option<SwarmId>, NodeId), &crate::Node> {
        let mut out = HashMap::new();
        for n in &flow.graph.nodes {
            out.insert((None, n.id.clone()), n);
        }
        for (sid, swarm) in &flow.swarms {
            for n in &swarm.graph.nodes {
                out.insert((Some(sid.clone()), n.id.clone()), n);
            }
        }
        out
    }
    fn collect_wires(flow: &Flow) -> HashMap<(Option<SwarmId>, WireId), &crate::Wire> {
        let mut out = HashMap::new();
        for w in &flow.graph.wires {
            out.insert((None, w.id.clone()), w);
        }
        for (sid, swarm) in &flow.swarms {
            for w in &swarm.graph.wires {
                out.insert((Some(sid.clone()), w.id.clone()), w);
            }
        }
        out
    }
    let old_n = collect_nodes(before);
    let new_n = collect_nodes(after);
    let old_w = collect_wires(before);
    let new_w = collect_wires(after);

    let mut out = AiHighlights::default();
    for (key, n) in new_n {
        match old_n.get(&key) {
            None => {
                out.added_nodes.insert(key);
            }
            Some(prev) if prev.kind != n.kind || prev.name != n.name || prev.color != n.color || prev.off != n.off => {
                out.modified_nodes.insert(key);
            }
            Some(_) => {}
        }
    }
    for (key, w) in new_w {
        match old_w.get(&key) {
            None => {
                out.added_wires.insert(key);
            }
            Some(prev) if prev.kind != w.kind || prev.from != w.from || prev.to != w.to || prev.retry != w.retry || prev.ask != w.ask => {
                out.modified_wires.insert(key);
            }
            Some(_) => {}
        }
    }
    out
}

/// Returns `true` iff every nested swarm node ID in `scope` still resolves inside `after`,
/// allowing the editor to stay inside an entered swarm during surgical AI edits.
pub fn scope_survives(after: &Flow, scope: &[NodeId]) -> bool {
    let mut graph = &after.graph;
    for nid in scope {
        if let Some(NodeKind::Swarm { swarm }) = graph.node(nid).map(|n| &n.kind)
            && let Some(sub) = after.swarms.get(swarm)
        {
            graph = &sub.graph;
        } else {
            return false;
        }
    }
    true
}

/// Complete framework-agnostic outcome of a Build-with-AI turn.
#[derive(Clone, Debug)]
pub struct AiTurnOutcome {
    pub text: String,
    pub flow: Option<Flow>,
    pub diff: Option<FlowDiff>,
    pub highlights: AiHighlights,
    pub verify_report: Option<ProofReport>,
    pub repair_ops: Vec<FlowOp>,
    pub verification_note: Option<String>,
    pub faults: Vec<answer::Fault>,
}

/// Outcome of clicking "Make Safe ($0)" on an unsafe flow.
#[derive(Clone, Debug)]
pub struct RepairOutcome {
    pub flow: Flow,
    pub highlights: AiHighlights,
    pub verify_report: ProofReport,
    pub remaining_repairs: Vec<FlowOp>,
    pub note: String,
}

/// Execute one Build-with-AI authoring turn using `FlowOp` JSONL IR (preferred) or legacy
/// raw JSON, running static formal verification and computing 1-click `$0` repair ops.
pub fn run_ai_turn<E>(
    before: &Flow,
    known: &Known,
    selected: &[String],
    request: &str,
    use_flow_ops: bool,
    model_label: &dyn Fn(&str) -> String,
    ask: impl FnMut(&str, &[String]) -> Result<(String, bool), E>,
) -> Result<AiTurnOutcome, E> {
    run_ai_turn_with_tries(before, known, selected, request, use_flow_ops, answer::TRIES, model_label, ask)
}

/// Same as [`run_ai_turn`] with an explicit attempt cap for `FlowOp` turns.
#[allow(clippy::too_many_arguments)] // Direct extension of `run_ai_turn` with an explicit retry budget.
pub fn run_ai_turn_with_tries<E>(
    before: &Flow,
    known: &Known,
    selected: &[String],
    request: &str,
    use_flow_ops: bool,
    max_tries: usize,
    model_label: &dyn Fn(&str) -> String,
    mut ask: impl FnMut(&str, &[String]) -> Result<(String, bool), E>,
) -> Result<AiTurnOutcome, E> {
    let answer: Answer = if use_flow_ops {
        let system = ops::ops_system_prompt(known);
        let prompt = ops::ops_user_prompt(before, selected, request);
        ops::build_ops_with_tries(prompt, before, known, max_tries, |turns| ask(&system, turns))?
    } else {
        let prompt = format!("The flow:\n```json\n{}\n```\n\nWhat the user wants: {request}", answer::compact(before));
        answer::build(prompt, before, known, |turns| ask("", turns))?
    };

    let Some(after) = answer.flow else {
        return Ok(AiTurnOutcome {
            text: answer.text,
            flow: None,
            diff: None,
            highlights: AiHighlights::default(),
            verify_report: None,
            repair_ops: Vec::new(),
            verification_note: None,
            faults: answer.faults,
        });
    };

    let highlights = compute_highlights(before, &after);
    let found = diff::diff(before, &after, model_label);
    let report = verify_flow(&after, VerifyPolicy::default());
    let repairs = if report.is_safe() { Vec::new() } else { repair_ops(&after, &report) };
    let verification_note = if report.is_safe() {
        Some("✓ Verified safe (V01–V04)".to_owned())
    } else {
        let details = report.violations.iter().take(2).map(|v| format!("[{}] {v}", v.code())).collect::<Vec<_>>().join("; ");
        Some(if repairs.is_empty() {
            format!("⚠ {} invariant(s): {details}", report.violations.len())
        } else {
            format!("⚠ {} invariant(s): {details} ({} deterministic $0 repair ready)", report.violations.len(), repairs.len())
        })
    };

    Ok(AiTurnOutcome {
        text: answer.text,
        flow: Some(after),
        diff: Some(found),
        highlights,
        verify_report: Some(report),
        repair_ops: repairs,
        verification_note,
        faults: answer.faults,
    })
}

/// Deterministically apply `repairs` at `$0` LLM cost and re-verify V01–V04 immediately.
pub fn apply_make_safe(current: &Flow, repairs: &[FlowOp]) -> Result<RepairOutcome, String> {
    let before_errors: BTreeSet<String> =
        validate::validate(current).into_iter().filter(|p| p.severity == Severity::Error).map(|p| p.message).collect();
    let mut candidate = current.clone();
    let lower = ops::apply_ops_incremental(&mut candidate, repairs)?;
    let introduced: Vec<&String> = lower.validation_errors.iter().filter(|err| !before_errors.contains(*err)).collect();
    if !introduced.is_empty() {
        return Err(format!("Automatic repair rejected because it would break flow validation: {}", introduced[0]));
    }
    let report = verify_flow(&candidate, VerifyPolicy::default());
    let highlights = compute_highlights(current, &candidate);
    let remaining = if report.is_safe() { Vec::new() } else { repair_ops(&candidate, &report) };
    let note = if report.is_safe() {
        "✓ Certified safe after deterministic $0 repair (V01–V04).".to_owned()
    } else {
        format!("Applied repair; {} invariant(s) remain.", report.violations.len())
    };
    Ok(RepairOutcome { flow: candidate, highlights, verify_report: report, remaining_repairs: remaining, note })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        FlowId, FlowLimits, Graph, Node, PrCommentFilter, TalkMode,
        model::Builtin,
        ops::{NodePatch, StepSpec},
    };

    #[test]
    fn ai_session_flowop_turn_detects_unsafe_pr_bot_and_make_safe_certifies_at_zero_cost() {
        let before = Flow {
            id: FlowId::new("pr-bot"),
            name: "PR Bot".into(),
            summary: String::new(),
            template: None,
            rev: 1,
            limits: FlowLimits::default(),
            talk: TalkMode::Wired,
            guards: Default::default(),
            origin: None,
            graph: Graph {
                nodes: vec![Node::new(NodeId::new("n1"), [40.0, 120.0], NodeKind::OnPrComment { filter: PrCommentFilter::Mentions })],
                wires: Vec::new(),
                comments: Vec::new(),
            },
            swarms: BTreeMap::new(),
        };

        let known = Known { models: Vec::new(), roles: Vec::new(), servers: Some(Vec::new()) };
        let fake_reply = concat!(
            "Added a Fixer agent followed by OpenPullRequest.\n```jsonl\n",
            r#"{"op":"build_pipeline","after":"n1","steps":[{"type":"agent","id":"fixer","role":"Fixer","instructions":"Fix PR","builtin":["editFiles","terminal"],"model":"@worker"},{"type":"open_pull_request","id":"pr1","draft":true}]}"#,
            "\n```"
        );

        let outcome = run_ai_turn(&before, &known, &[], "add fixer -> PR", true, &|s| s.to_owned(), |_sys, _turns| {
            Ok::<_, String>((fake_reply.to_owned(), false))
        })
        .unwrap();

        let unsafe_flow = outcome.flow.expect("flow built");
        assert!(outcome.highlights.added_nodes.contains(&(None, NodeId::new("fixer"))));
        assert!(outcome.highlights.added_nodes.contains(&(None, NodeId::new("pr1"))));
        assert!(!outcome.verify_report.as_ref().unwrap().is_safe());
        assert!(!outcome.repair_ops.is_empty());

        // Apply 1-click deterministic Make Safe ($0 LLM cost)
        let repaired = apply_make_safe(&unsafe_flow, &outcome.repair_ops).unwrap();
        assert!(repaired.verify_report.is_safe(), "repaired flow must be V01-V04 safe: {:?}", repaired.verify_report.violations);
        assert!(repaired.remaining_repairs.is_empty());
        assert!(!repaired.highlights.added_nodes.is_empty(), "inserted AskMeFirst gate should be highlighted");

        // Surgical UpdateNode highlights modified node without losing positions
        let mut updated = repaired.flow.clone();
        ops::apply_ops_incremental(
            &mut updated,
            &[FlowOp::UpdateNode {
                id: "fixer".into(),
                scope: None,
                patch: NodePatch { instructions: Some("Fix PR and add regression tests.".into()), ..Default::default() },
            }],
        )
        .unwrap();
        let mod_hl = compute_highlights(&repaired.flow, &updated);
        assert!(mod_hl.added_nodes.is_empty());
        assert!(mod_hl.modified_nodes.contains(&(None, NodeId::new("fixer"))));
        assert!(scope_survives(&updated, &[]));
        let _ = (Builtin::EditFiles, StepSpec::ReportToYou { id: None });
    }

    #[test]
    fn mcp_cache_avoids_repeated_probes_within_ttl() {
        let mut calls = 0usize;
        let path = std::env::temp_dir().join("dove-mcp-cache-unit-test");
        let a = cached_mcp_tools(&path, |_| {
            calls += 1;
            Some(vec![("github".into(), vec!["create_pr".into()])])
        });
        let b = cached_mcp_tools(&path, |_| {
            calls += 1;
            Some(vec![("should-not-run".into(), Vec::new())])
        });
        assert_eq!(calls, 1);
        assert_eq!(a, b);
        invalidate_mcp_cache(Some(&path));
        let c = cached_mcp_tools(&path, |_| {
            calls += 1;
            Some(vec![("linear".into(), vec!["create_issue".into()])])
        });
        assert_eq!(calls, 2);
        assert_ne!(a, c);
    }

    #[test]
    fn compute_highlights_isolates_matching_ids_across_scopes() {
        let sid = SwarmId::new("sw1");
        let mut before = crate::templates::template("blank").expect("blank template");
        before.graph.nodes.push(Node::new(NodeId::new("n10"), [0.0, 0.0], NodeKind::Swarm { swarm: sid.clone() }));
        let mut inner = Graph::default();
        inner.nodes.push(Node::new(NodeId::new("n1"), [0.0, 0.0], NodeKind::SwarmInput));
        before.swarms.insert(sid.clone(), crate::model::Swarm { name: "Sub".into(), graph: inner, ..Default::default() });

        let mut after = before.clone();
        after.swarms.get_mut(&sid).unwrap().graph.nodes[0].name = "Renamed".into();
        let hl = compute_highlights(&before, &after);
        assert!(hl.nodes_in(None).is_empty(), "top-level n1 must not be highlighted when sw1/n1 changed");
        assert!(hl.nodes_in(Some(&sid)).contains(&NodeId::new("n1")));
    }
}
