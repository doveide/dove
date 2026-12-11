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

#[test]
fn the_default_fixture_compiles_as_the_builtin_flow() {
    let defs = bundled();
    let fixture = build(&fixture("default"), &defs, Routing::Inherit, false);
    let builtin = builtin(&defs, Routing::Inherit);
    assert_eq!(*fixture.flow, *builtin.flow);
    for (path, agent) in &builtin.agents {
        let same = &fixture.agents[path];
        assert_eq!((&same.def, &same.mcp, &same.children, &same.host_tools), (&agent.def, &agent.mcp, &agent.children, &agent.host_tools));
    }
}

#[test]
fn agent_nodes_become_definitions_with_their_grants_children_and_limits() {
    let compiled = build(&fixture("reverse-engineering"), &bundled(), Routing::Inherit, false);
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
    let compiled = build(&fixture("research-build"), &bundled(), Routing::Inherit, false);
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
