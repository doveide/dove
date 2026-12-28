//! The graph helpers of a run.

use core::prelude::v1::test;

use super::*;

fn fixture(name: &str) -> dove_flow::Flow {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures").join(name);
    dove_flow::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn paths_and_scopes() {
    assert_eq!(split("n3/s2"), ("n3/", "s2"));
    assert_eq!(split("n3"), ("", "n3"));
    assert_eq!(scopes_of("n3/x/s2"), vec!["n3/".to_owned(), "n3/x/".to_owned()]);
    assert!(scopes_of("n3").is_empty());
    assert_eq!(tail("héllo", 3), "llo");
    assert_eq!(tail("héllo", 4), "llo", "a cut inside a character moves past it");
    assert_eq!(first_line("\n  first\nsecond", "x"), "first");
    assert_eq!(first_line("  ", "x"), "x");
    let long = format!("Reviewer found no bugs by reading only; {} nothing was built or run.", "word ".repeat(40));
    let cut = first_line(&long, "x");
    assert!(cut.ends_with("word…"), "a long line ends at a word: {cut}");
    assert!(cut.chars().count() <= 201);
}

#[test]
fn swarm_scopes_resolve_to_their_graphs() {
    let flow = fixture("research-build.dove-flow");
    let top = graph_at(&flow, "").unwrap();
    assert!(top.nodes.iter().any(|node| node.id.as_str() == "n3"));
    let research = graph_at(&flow, "n3/").unwrap();
    assert!(research.nodes.iter().any(|node| node.id.as_str() == "s2"));
    let build = graph_at(&flow, "n4/").unwrap();
    assert!(build.nodes.iter().any(|node| node.id.as_str() == "b3"));
    assert!(graph_at(&flow, "n6/").is_none(), "an agent node has no scope");
    assert!(graph_at(&flow, "n9/").is_none());
}

#[test]
fn retry_instruction_carries_the_failure() {
    let payload = Payload::text("2 failing:\n  parse_header: expected 4, got 3");
    let text = retry_instruction("Tests pass?", &payload);
    assert!(text.starts_with("‘Tests pass?’ said no after your change:"), "{text}");
    assert!(text.contains("parse_header: expected 4, got 3") && text.ends_with("Fix it, then yield your result again."));
}

#[test]
fn a_saved_outcome_reads_back_as_it_ended() {
    for outcome in [RunOutcome::Success, RunOutcome::Stopped, RunOutcome::Failure("2 failing".into())] {
        assert_eq!(saved_outcome(&outcome_name(&outcome)), Some(outcome));
    }
    assert_eq!(saved_outcome("running"), None);
}

#[test]
fn loop_body_scope_isolates_body_nodes_swarms_and_retries_from_siblings() {
    let raw = serde_json::json!({
        "format": "dove-flow",
        "version": 1,
        "id": "0193c2e4-0000-7000-8000-000000000930",
        "name": "Loop scope",
        "limits": { "budget": 5.0, "maxAgents": 4, "maxDepth": 2 },
        "talk": "wired",
        "graph": {
            "nodes": [
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
                { "id": "lp", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "passed" }, "maxRounds": 2 },
                { "id": "a", "at": [0, 0], "kind": "agent", "role": "InLoop", "model": "anthropic/claude-opus-5-5" },
                { "id": "chk", "at": [0, 0], "kind": "runTests", "title": "LoopCheck" },
                { "id": "sw", "at": [0, 0], "kind": "swarm", "swarm": "sub" },
                { "id": "sib", "at": [0, 0], "kind": "agent", "role": "Sibling", "model": "anthropic/claude-opus-5-5" },
                { "id": "sib_chk", "at": [0, 0], "kind": "runTests", "title": "SibCheck" },
                { "id": "after", "at": [0, 0], "kind": "runCommand", "title": "After", "command": "echo done" },
                { "id": "r", "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" }
            ],
            "wires": [
                { "id": "w1", "kind": "runsNext", "from": { "node": "p", "port": "then" }, "to": { "node": "par", "port": "start" } },
                { "id": "w2", "kind": "handsWorkTo", "from": { "node": "p", "port": "task" }, "to": { "node": "par", "port": "task" } },
                { "id": "w3", "kind": "runsNext", "from": { "node": "par", "port": "a" }, "to": { "node": "lp", "port": "start" } },
                { "id": "w4", "kind": "handsWorkTo", "from": { "node": "par", "port": "b" }, "to": { "node": "sib", "port": "task" } },
                { "id": "w5", "kind": "runsNext", "from": { "node": "lp", "port": "body" }, "to": { "node": "a", "port": "start" } },
                { "id": "w6", "kind": "runsNext", "from": { "node": "a", "port": "then" }, "to": { "node": "chk", "port": "check" } },
                { "id": "w7", "kind": "runsNext", "from": { "node": "chk", "port": "no" }, "to": { "node": "a", "port": "start" }, "retry": 1 },
                { "id": "w8", "kind": "runsNext", "from": { "node": "chk", "port": "yes" }, "to": { "node": "sw", "port": "start" } },
                { "id": "w9", "kind": "runsNext", "from": { "node": "sw", "port": "then" }, "to": { "node": "lp", "port": "again" } },
                { "id": "w10", "kind": "runsNext", "from": { "node": "lp", "port": "done" }, "to": { "node": "after", "port": "run" } },
                { "id": "w11", "kind": "runsNext", "from": { "node": "after", "port": "then" }, "to": { "node": "r", "port": "report" } },
                { "id": "w12", "kind": "runsNext", "from": { "node": "sib", "port": "then" }, "to": { "node": "sib_chk", "port": "check" } },
                { "id": "w13", "kind": "runsNext", "from": { "node": "sib_chk", "port": "no" }, "to": { "node": "sib", "port": "start" }, "retry": 1 }
            ]
        },
        "swarms": {
            "sub": {
                "name": "Sub",
                "graph": {
                    "nodes": [
                        { "id": "in", "at": [0, 0], "kind": "swarmInput" },
                        { "id": "out", "at": [0, 0], "kind": "swarmOutput", "outputs": ["res"] }
                    ],
                    "wires": []
                }
            }
        }
    });
    let flow = dove_flow::parse(&raw.to_string()).unwrap();
    let (nodes, swarms, retries) = loop_body_scope(&flow, "lp");
    assert!(nodes.contains("a") && nodes.contains("chk") && nodes.contains("sw"), "{nodes:?}");
    assert!(
        !nodes.contains("lp") && !nodes.contains("sib") && !nodes.contains("sib_chk") && !nodes.contains("after") && !nodes.contains("r"),
        "{nodes:?}"
    );
    assert_eq!(swarms, vec!["sw/".to_owned()]);
    assert!(retries.contains("w7"), "{retries:?}");
    assert!(!retries.contains("w13"), "sibling retry wire outside loop must not be reset: {retries:?}");
}

#[test]
fn reset_swarm_scope_clears_inner_state_and_keeps_outer_and_cumulative_counters() {
    let mut state = State::default();
    state.data.insert(("n3/out".into(), "findings".into()), vec![Payload::text("round 1")]);
    state.data.insert(("r".into(), "results".into()), vec![Payload::text("keep outer")]);
    state.work.insert("n3".into(), Payload::text("swarm task"));
    state.work.insert("n3/a".into(), Payload::text("inner task"));
    state.joins.insert("n3/j".into(), JoinRound::default());
    state.joins.insert("top_j".into(), JoinRound::default());
    state.rounds.insert("n3/lp".into(), 2);
    state.rounds.insert("top_lp".into(), 2);
    state.loop_totals.insert("n3/lp".into(), 5);
    state.retries.insert("n3/w1".into(), 1);
    state.retries.insert("w1".into(), 1);
    state.exec_join_blocked.insert(("n3/ej".into(), "start".into()), "conflict".into());
    state.exec_join_blocked.insert(("top_ej".into(), "start".into()), "conflict".into());
    state.asked.insert("n3/*".into(), 3);

    FlowRun::reset_swarm_scope_locked(&mut state, "n3/");

    assert!(!state.data.contains_key(&("n3/out".into(), "findings".into())));
    assert!(state.data.contains_key(&("r".into(), "results".into())));
    assert!(state.work.contains_key("n3"), "swarm node's own work must stay intact");
    assert!(!state.work.contains_key("n3/a"));
    assert!(!state.joins.contains_key("n3/j") && state.joins.contains_key("top_j"));
    assert!(!state.rounds.contains_key("n3/lp") && state.rounds.contains_key("top_lp"));
    assert_eq!(state.loop_totals.get("n3/lp"), Some(&5), "cumulative nested-loop cap must stay intact");
    assert!(!state.retries.contains_key("n3/w1") && state.retries.contains_key("w1"));
    assert!(!state.exec_join_blocked.contains_key(&("n3/ej".into(), "start".into())));
    assert!(state.exec_join_blocked.contains_key(&("top_ej".into(), "start".into())));
    assert_eq!(state.asked.get("n3/*"), Some(&3), "per-run team question limit must stay intact");
}
