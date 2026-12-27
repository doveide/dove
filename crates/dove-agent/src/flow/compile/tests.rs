use core::prelude::v1::test;
use std::path::Path;

use super::*;
use crate::subagent::discover_agents;

fn fixture(name: &str) -> Flow {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures").join(format!("{name}.dove-flow"));
    dove_flow::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The bundled definitions (no project or user ones).
fn bundled() -> Vec<AgentDef> {
    let dir = std::env::temp_dir().join(format!("dove-flow-compile-{}", uuid::Uuid::now_v7()));
    let defs = discover_agents(&dir.join("project"), &dir.join("agent"));
    assert_eq!(defs.iter().map(|def| def.name.as_str()).collect::<Vec<_>>(), ["worker", "runner", "reviewer"]);
    defs
}

fn path(text: &str) -> NodePath {
    text.into()
}

#[test]
fn the_bundled_definitions_are_the_flow_crates() {
    let defs: Vec<Definition> = bundled().iter().map(definition).collect();
    assert_eq!(defs, dove_flow::default::bundled());
}

#[test]
fn the_builtin_flow_runs_the_definitions_unchanged() {
    let defs = bundled();
    for routing in [Routing::Inherit, Routing::Mixed] {
        let compiled = builtin(&defs, routing);
        assert!(compiled.is_builtin());
        assert_eq!((compiled.mode, compiled.entry.as_deref()), (RunMode::Entry, Some("lead")));
        assert!(compiled.talk.is_none(), "messaging stays open");
        assert_eq!((compiled.limits.max_agents, compiled.max_depth()), (32, 2));
        let lead = compiled.agent("lead").unwrap();
        assert_eq!(lead.def.tools, None, "the lead has every tool");
        assert_eq!((lead.mcp.clone(), lead.host_tools.clone(), lead.leads), (McpAllow::All, vec!["debug"], true));
        assert_eq!(lead.children, [path("worker"), path("runner"), path("reviewer")]);
        let children: Vec<AgentDef> = compiled.children_of(Some(&path("lead"))).into_iter().map(|child| child.def.clone()).collect();
        assert_eq!(children, defs, "the lead's task lists today's definitions");
        for leaf in ["worker", "runner", "reviewer"] {
            let agent = compiled.agent(leaf).unwrap();
            assert!(agent.children.is_empty() && agent.host_tools.is_empty(), "{leaf}: helpers don't delegate");
            assert_eq!(agent.mcp == McpAllow::All, leaf == "worker", "{leaf}");
        }
        let worker = compiled.agent("worker").unwrap();
        assert_eq!((worker.copies, worker.mcp.clone(), worker.parent_picks_model), (32, McpAllow::All, routing == Routing::Mixed));
        assert_eq!(compiled.child_named(Some(&path("lead")), "runner").map(|child| &*child.path), Some("runner"));
        assert!(compiled.child_named(Some(&path("runner")), "worker").is_none());
    }
}

fn build_unchecked(flow: &Flow, definitions: &[AgentDef], routing: Routing) -> Compiled {
    let verification = ProofReport { violations: Vec::new(), tainted_nodes: BTreeMap::new(), dominators: BTreeMap::new() };
    build(flow, definitions, routing, false, verification, false)
}

#[test]
fn the_default_fixture_compiles_as_the_builtin_flow() {
    let defs = bundled();
    let fixture = build_unchecked(&fixture("default"), &defs, Routing::Inherit);
    let builtin = builtin(&defs, Routing::Inherit);
    assert_eq!(*fixture.flow, *builtin.flow);
    for (path, agent) in &builtin.agents {
        let same = &fixture.agents[path];
        assert_eq!((&same.def, &same.mcp, &same.children, &same.host_tools), (&agent.def, &agent.mcp, &agent.children, &agent.host_tools));
    }
}

#[test]
fn agent_nodes_become_definitions_with_their_grants_children_and_limits() {
    let compiled = build_unchecked(&fixture("reverse-engineering"), &bundled(), Routing::Inherit);
    assert_eq!((compiled.mode, compiled.entry.as_deref()), (RunMode::Entry, Some("n2")));
    let orchestrator = compiled.agent("n2").unwrap();
    assert!(orchestrator.leads);
    assert_eq!(orchestrator.children, [path("n3"), path("n5")]);
    assert_eq!(orchestrator.def.model, ["anthropic/claude-opus-5-5"]);
    assert_eq!(orchestrator.def.thinking, Some(dove_llm::Effort::High));
    assert!(orchestrator.def.tools.as_ref().unwrap().contains(&"ask".to_owned()), "the entry agent asks the user");

    let cpp = compiled.agent("n3").unwrap();
    assert_eq!(cpp.def.name, "cpp_agent");
    assert_eq!(cpp.def.description, "Writes and fixes the engine's C++ code; builds and debugs it.");
    assert_eq!(cpp.def.system_prompt, "Keep the engine's coding style. Build before you report.");
    assert_eq!(
        cpp.def.tools.as_deref().unwrap(),
        [
            "read",
            "search",
            "files",
            "plan",
            "show_image",
            "lsp",
            "memory_recall",
            "memory_read",
            "bash",
            "service",
            "build",
            "write",
            "edit"
        ]
    );
    assert_eq!(cpp.host_tools, ["debug"]);
    assert!(!cpp.read_only_lsp && cpp.def.isolated && cpp.merge == Some(MergeMode::Patch));
    assert_eq!((cpp.copies, cpp.budget_per_task, cpp.mcp.clone()), (3, Some(3.0), McpAllow::None));
    assert!(cpp.children.is_empty());

    let ida = compiled.agent("n5").unwrap();
    assert_eq!((ida.def.name.as_str(), ida.children.clone()), ("ida_agent", vec![path("n6")]));
    assert!(ida.mcp.allows("ida", "anything") && !ida.mcp.allows("slack", "post_message"));

    let summarizer = compiled.agent("n6").unwrap();
    assert!(summarizer.read_only_lsp && summarizer.def.mcp);
    assert_eq!(
        summarizer.def.tools.as_deref().unwrap(),
        ["read", "search", "files", "plan", "show_image", "lsp", "memory_recall", "memory_read"]
    );
    assert!(summarizer.mcp.allows("ida", "decompile") && !summarizer.mcp.allows("ida", "patch_bytes"));
    assert!(summarizer.def.output.is_some(), "its structured result");
    assert_eq!(summarizer.def.thinking, Some(dove_llm::Effort::Low));

    let talk = compiled.talk.as_ref().expect("a wired flow filters messages");
    assert!(talk.allows(Some(&path("n3")), Some(&path("n5")), super::super::Kin::Other));
    assert!(!talk.allows(Some(&path("n6")), Some(&path("n3")), super::super::Kin::Other));
    assert_eq!(talk.wire(Some(&path("n5")), Some(&path("n3"))).as_deref(), Some("w12"));
}

#[test]
fn a_flow_that_fans_out_first_runs_in_conductor_mode_and_swarms_nest() {
    let compiled = build_unchecked(&fixture("research-build"), &bundled(), Routing::Inherit);
    assert_eq!((compiled.mode, compiled.entry.clone()), (RunMode::Conductor, None));
    assert!(compiled.children_of(None).is_empty());
    let research = compiled.agent("n3/s2").unwrap();
    assert_eq!(research.children, [path("n3/s3"), path("n3/s4")]);
    assert_eq!(compiled.agent("n3/s4").unwrap().def.name, "docs_reader");
    assert_eq!(compiled.agent("n4/b3").unwrap().def.name, "cpp_coder");
    assert_eq!(compiled.agent("n6").unwrap().def.name, "synthesizer");
    let talk = compiled.talk.as_ref().unwrap();
    assert!(talk.allows(Some(&path("n3/s2")), Some(&path("n4/b2")), super::super::Kin::Other), "a swarm end is its lead");
    assert_eq!(compiled.agents.len(), 7);
}

#[test]
fn roles_become_task_names() {
    assert_eq!(slug("IDA Agent"), "ida_agent");
    assert_eq!(slug("C++ Agent"), "cpp_agent");
    assert_eq!(slug("  Docs reader! "), "docs_reader");
    assert_eq!(slug("***"), "agent");
}

#[test]
fn compile_enforces_tiered_flow_verification_with_allow_unsafe_override() {
    use dove_flow::{Condition, FlowId, Node, PortId, PortRef, Schedule, Wire, WireId};

    let defs = bundled();
    let mk_flow = |id: &str, name: &str| Flow {
        id: FlowId::new(id),
        name: name.into(),
        summary: String::new(),
        rev: 1,
        limits: FlowLimits::default(),
        talk: TalkMode::Wired,
        graph: Graph::default(),
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    };
    let mk_wire = |id: &str, kind: WireKind, from: (&str, &str), to: (&str, &str)| {
        Wire::new(
            WireId::new(id),
            kind,
            PortRef { node: NodeId::new(from.0), port: PortId::new(from.1) },
            PortRef { node: NodeId::new(to.0), port: PortId::new(to.1) },
        )
    };
    let mk_agent = |id: &str, role: &str, builtins: &[Builtin], own_worktree: bool| {
        let mut a = AgentNode { role: role.into(), ..Default::default() };
        a.tools.builtin = builtins.iter().copied().collect();
        a.limits.own_worktree = own_worktree;
        a.limits.merge = own_worktree.then_some(dove_flow::MergeMode::Patch);
        Node::new(NodeId::new(id), [0.0, 0.0], NodeKind::Agent(a))
    };

    // 1. V01 + V03 blocking flow fails compile() by default and succeeds with allow_unsafe=true.
    let mut unsafe_flow = mk_flow("unsafe-v01-v03", "Unsafe V01+V03");
    unsafe_flow.graph.nodes = vec![
        Node::new(NodeId::new("prompt"), [0.0, 0.0], NodeKind::OnPrompt),
        Node::new(NodeId::new("par"), [180.0, 0.0], NodeKind::Parallel { lanes: 2 }),
        mk_agent("web_coder", "WebCoder", &[Builtin::Web, Builtin::EditFiles], false),
        mk_agent("peer_coder", "PeerCoder", &[Builtin::EditFiles], false),
        Node::new(NodeId::new("join"), [560.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
        Node::new(
            NodeId::new("cmd"),
            [740.0, 0.0],
            NodeKind::RunCommand { title: "Deploy".into(), command: "echo deploy".into(), timeout_secs: None },
        ),
    ];
    unsafe_flow.graph.wires = vec![
        mk_wire("w1", WireKind::RunsNext, ("prompt", "then"), ("par", "start")),
        mk_wire("w2", WireKind::HandsWorkTo, ("prompt", "task"), ("par", "task")),
        mk_wire("w3", WireKind::HandsWorkTo, ("par", "a"), ("web_coder", "task")),
        mk_wire("w4", WireKind::HandsWorkTo, ("par", "b"), ("peer_coder", "task")),
        mk_wire("w5", WireKind::Results, ("web_coder", "result"), ("join", "a")),
        mk_wire("w6", WireKind::Results, ("peer_coder", "result"), ("join", "b")),
        mk_wire("w7", WireKind::RunsNext, ("join", "then"), ("cmd", "run")),
    ];
    let Err(errs) = compile(&unsafe_flow, &defs, Routing::Inherit) else {
        panic!("V01 + V03 flow must fail strict compile()");
    };
    assert!(errs.iter().any(|p| p.code == "V01" && p.severity == Severity::Error), "{errs:?}");
    assert!(errs.iter().any(|p| p.code == "V03" && p.severity == Severity::Error), "{errs:?}");
    let allowed = compile_with(&unsafe_flow, &defs, Routing::Inherit, CompileOptions { allow_unsafe: true })
        .expect("allow_unsafe must bypass blocking verification errors");
    assert!(allowed.allow_unsafe);
    assert!(allowed.verification.has_blocking_violations(&unsafe_flow));

    // 2. V06 MutuallyExclusiveJoin fails strict compile().
    let mut deadlocked = mk_flow("v06-deadlock", "Deadlocked Join");
    deadlocked.graph.nodes = vec![
        Node::new(NodeId::new("prompt"), [0.0, 0.0], NodeKind::OnPrompt),
        Node::new(NodeId::new("br"), [200.0, 0.0], NodeKind::Branch { condition: Condition::Passed }),
        Node::new(
            NodeId::new("yes_cmd"),
            [350.0, -80.0],
            NodeKind::RunCommand { title: "Yes branch".into(), command: "echo yes".into(), timeout_secs: None },
        ),
        Node::new(
            NodeId::new("no_cmd"),
            [350.0, 80.0],
            NodeKind::RunCommand { title: "No branch".into(), command: "echo no".into(), timeout_secs: None },
        ),
        Node::new(NodeId::new("join"), [520.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
    ];
    deadlocked.graph.wires = vec![
        mk_wire("w1", WireKind::RunsNext, ("prompt", "then"), ("br", "check")),
        mk_wire("w2", WireKind::RunsNext, ("br", "yes"), ("yes_cmd", "run")),
        mk_wire("w3", WireKind::RunsNext, ("br", "no"), ("no_cmd", "run")),
        mk_wire("w4", WireKind::Results, ("yes_cmd", "output"), ("join", "a")),
        mk_wire("w5", WireKind::Results, ("no_cmd", "output"), ("join", "b")),
    ];
    let Err(errs) = compile(&deadlocked, &defs, Routing::Inherit) else {
        panic!("V06 mutually exclusive WaitForAll must fail strict compile()");
    };
    assert!(errs.iter().any(|p| p.code == "V06" && p.severity == Severity::Error), "{errs:?}");

    // 3. Advisory-only rules (V02/V04/headless V06) do NOT block compile().
    let mut advisory = mk_flow("advisory-only", "Advisory Only");
    advisory.limits.budget = Some(5.0);
    advisory.graph.nodes = vec![
        Node::new(NodeId::new("sched"), [0.0, 0.0], NodeKind::OnSchedule { schedule: Schedule::Daily { at: "09:00".into() } }),
        Node::new(NodeId::new("tst"), [150.0, 0.0], NodeKind::RunTests { title: "Tests".into(), command: None, filter: None }),
        mk_agent("ed", "Editor", &[Builtin::EditFiles], true),
        Node::new(NodeId::new("pr"), [450.0, 0.0], NodeKind::OpenPullRequest { title: "PR".into(), draft: true }),
    ];
    advisory.graph.wires = vec![
        mk_wire("w1", WireKind::RunsNext, ("sched", "then"), ("tst", "check")),
        mk_wire("w2", WireKind::RunsNext, ("tst", "yes"), ("ed", "start")),
        mk_wire("w3", WireKind::HandsWorkTo, ("sched", "task"), ("ed", "task")),
        mk_wire("w4", WireKind::RunsNext, ("ed", "then"), ("pr", "open")),
    ];
    let compiled = compile(&advisory, &defs, Routing::Inherit).expect("advisory-only V02/V04/V06(headless) must not block compile()");
    assert!(!compiled.verification.is_safe());
    assert!(!compiled.verification.has_blocking_violations(&advisory));
}

#[test]
fn all_bundled_and_gallery_templates_compile_cleanly_under_v07_v08_v09() {
    let defs = bundled();
    for listed in dove_flow::templates::TEMPLATES {
        let flow = dove_flow::templates::template(listed.id).expect("template exists");
        let res = compile(&flow, &defs, Routing::Inherit);
        if matches!(listed.id, "research-build" | "reverse-engineering") {
            // Intentionally pair web-reading agents directly with an unapproved Slack destination (blocking V01).
            // Verify zero V07/V08/V09 blocking errors, and that allow_unsafe compiles cleanly.
            let errs = res.err().unwrap_or_default();
            assert!(errs.iter().all(|p| p.code == "V01"), "template `{}` unexpected non-V01 errors: {errs:?}", listed.id);
            assert!(compile_with(&flow, &defs, Routing::Inherit, CompileOptions { allow_unsafe: true }).is_ok());
        } else {
            assert!(res.is_ok(), "bundled template `{}` failed compile: {:?}", listed.id, res.err());
        }
    }
    for entry in dove_flow::gallery::GALLERY {
        let flow = dove_flow::gallery::gallery(entry.id).expect("gallery exists");
        let res = compile(&flow, &defs, Routing::Inherit);
        if let Err(errs) = &res {
            assert!(
                !errs.iter().any(|p| matches!(p.code, "V07" | "V08" | "V09")),
                "gallery template `{}` failed V07/V08/V09 compile: {errs:?}",
                entry.id
            );
        }
    }
}

#[test]
fn compile_rejects_blocking_v07_v08_v09_and_propagates_owns() {
    use dove_flow::{
        AgentLimits, AgentNode, Builtin, CommitMessage, Condition, MergeMode, Node, NodeId, NodeKind, PortId, PortRef, ToolGrants, Wire,
        WireId, WireKind,
    };
    use serde_json::json;

    let defs = bundled();

    // 1. Blocking V07 (UnmergedWorktreePublish) rejected at compile time; advisory (UngatedWorktreePublish) allowed!
    let mut v07 = dove_flow::templates::template("blank").unwrap();
    let trig = v07.graph.nodes[0].id.clone();
    v07.graph.nodes.retain(|n| n.id == trig);
    v07.graph.wires.clear();
    v07.graph.nodes.extend([
        Node::new(
            NodeId::new("c"),
            [200.0, 0.0],
            NodeKind::Agent(AgentNode {
                role: "Coder".into(),
                tools: ToolGrants { builtin: [Builtin::EditFiles].into(), ..Default::default() },
                limits: AgentLimits {
                    own_worktree: true,
                    merge: Some(MergeMode::Review),
                    owns: vec!["src/auth/**".into()],
                    ..Default::default()
                },
                ..Default::default()
            }),
        ),
        Node::new(NodeId::new("cm"), [400.0, 0.0], NodeKind::Commit { message: CommitMessage::Written, push: false }),
    ]);
    v07.graph.wires.extend([
        Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig.clone(), port: PortId::new("then") },
            PortRef { node: NodeId::new("c"), port: PortId::new("start") },
        ),
        Wire::new(
            WireId::new("w1t"),
            WireKind::HandsWorkTo,
            PortRef { node: trig.clone(), port: PortId::new("task") },
            PortRef { node: NodeId::new("c"), port: PortId::new("task") },
        ),
        Wire::new(
            WireId::new("w2"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("c"), port: PortId::new("then") },
            PortRef { node: NodeId::new("cm"), port: PortId::new("run") },
        ),
    ]);
    let err = compile(&v07, &defs, Routing::Inherit).err().expect("V07 blocking must fail compile");
    assert!(err.iter().any(|p| p.code == "V07" && p.severity == Severity::Error), "{err:?}");
    // Explicit override allows compilation when requested.
    assert!(compile_with(&v07, &defs, Routing::Inherit, CompileOptions { allow_unsafe: true }).is_ok());

    // Setting merge: None (inherits isolation.merge = Patch) turns it into advisory-only UngatedWorktreePublish -> compiles and propagates `owns`!
    if let NodeKind::Agent(a) = &mut v07.graph.nodes[1].kind {
        a.limits.merge = None;
    }
    let compiled = compile(&v07, &defs, Routing::Inherit).expect("advisory V07 (merge: None) must compile");
    assert_eq!(compiled.agent("c").unwrap().owns, vec!["src/auth/**".to_owned()]);

    // 2. Blocking V08 (UnknownFieldReference) rejected at compile time.
    let mut solo = dove_flow::templates::template("solo-reviewer").unwrap();
    for n in &mut solo.graph.nodes {
        if let NodeKind::Branch { condition: Condition::Field { path, .. } } = &mut n.kind {
            *path = "verdcit".into();
        }
    }
    let err_v08 = compile(&solo, &defs, Routing::Inherit).err().expect("V08 field typo must fail compile");
    assert!(err_v08.iter().any(|p| p.code == "V08" && p.severity == Severity::Error), "{err_v08:?}");

    // 3. Blocking V08 (InvalidOutputSchema) rejected at compile time.
    let mut bad_schema = dove_flow::templates::template("blank").unwrap();
    if let NodeKind::TeamLead(a) = &mut bad_schema.graph.nodes[1].kind {
        a.output = Some(json!({ "properties": {} }));
    }
    let err_schema = compile(&bad_schema, &defs, Routing::Inherit).err().expect("V08 invalid schema must fail compile");
    assert!(err_schema.iter().any(|p| p.code == "V08" && p.severity == Severity::Error), "{err_schema:?}");

    // 4. Blocking V09 (InvalidOwnershipGlob & OverlappingOwnership) rejected at compile time.
    let mut bad_glob = dove_flow::templates::template("blank").unwrap();
    if let NodeKind::TeamLead(a) = &mut bad_glob.graph.nodes[1].kind {
        a.limits.owns = vec!["../secret/**".into()];
    }
    let err_v09 = compile(&bad_glob, &defs, Routing::Inherit).err().expect("V09 invalid glob must fail compile");
    assert!(err_v09.iter().any(|p| p.code == "V09" && p.severity == Severity::Error), "{err_v09:?}");
}
