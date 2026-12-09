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
