use super::*;
use crate::model::{AgentNode, NodeId};

fn solo() -> Flow {
    crate::templates::template("solo-reviewer").unwrap()
}

fn set_model(flow: &mut Flow, id: &str, model: &str) {
    let node = flow.graph.nodes.iter_mut().find(|node| node.id.as_str() == id).unwrap();
    if let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = &mut node.kind {
        *agent = AgentNode { model: model.into(), ..agent.clone() };
    }
}

/// Changes only one side made are both kept; moving a node never conflicts.
#[test]
fn one_sided_changes_merge_by_themselves() {
    let base = solo();
    let mut yours = base.clone();
    set_model(&mut yours, "n2", "anthropic/claude-haiku-5");
    yours.graph.nodes[2].at = [5.0, 5.0];
    let mut theirs = base.clone();
    set_model(&mut theirs, "n3", "anthropic/claude-opus-5-5");
    theirs.graph.nodes[2].at = [9.0, 9.0];
    theirs.name = "Solo, reviewed".into();
    let merge = merge(&base, &yours, &theirs, &diff::model_label);
    assert!(merge.conflicts.is_empty(), "{:?}", merge.conflicts);
    let merged = merge.resolve(&[]).unwrap();
    let mut expected = yours.clone();
    set_model(&mut expected, "n3", "anthropic/claude-opus-5-5");
    expected.name = "Solo, reviewed".into();
    assert!(diff::same(&merged, &expected), "{merged:#?}");
    assert_eq!(merged.graph.nodes[2].at, [5.0, 5.0]);
}

/// Both changed one model: a conflict that names it, and the pick decides.
#[test]
fn both_changed_one_node_asks_which() {
    let base = solo();
    let mut yours = base.clone();
    set_model(&mut yours, "n3", "anthropic/claude-haiku-5");
    let mut theirs = base.clone();
    set_model(&mut theirs, "n3", "anthropic/claude-opus-5-5");
    // A node only they removed goes, with its wires.
    theirs.graph.nodes.retain(|node| node.id.as_str() != "n5");
    theirs.graph.wires.retain(|wire| wire.to.node.as_str() != "n5");
    let merge = merge(&base, &yours, &theirs, &diff::model_label);
    let lines: Vec<(&str, &str, &str)> =
        merge.conflicts.iter().map(|conflict| (conflict.title.as_str(), conflict.yours.as_str(), conflict.theirs.as_str())).collect();
    assert_eq!(lines, [("Reviewer's model", "Haiku 5", "Opus 5.5")]);
    let mine = merge.resolve(&[Side::Yours]).unwrap();
    let theirs_pick = merge.resolve(&[Side::Theirs]).unwrap();
    let model = |flow: &Flow| flow.graph.node(&NodeId::new("n3")).and_then(|node| node.kind.agent()).unwrap().model.clone();
    assert_eq!(model(&mine), "anthropic/claude-haiku-5");
    assert_eq!(model(&theirs_pick), "anthropic/claude-opus-5-5");
    assert!(mine.graph.node(&NodeId::new("n5")).is_none());
    assert!(mine.graph.wires.iter().all(|wire| wire.to.node.as_str() != "n5"));
}

/// Both changed the limits: the line says only what differs, in words.
#[test]
fn both_changed_limits_reads_in_words() {
    let base = solo();
    let mut yours = base.clone();
    yours.limits.budget = Some(7.0);
    let mut theirs = base.clone();
    theirs.limits.budget = Some(12.0);
    let merge = merge(&base, &yours, &theirs, &diff::model_label);
    let lines: Vec<(&str, &str, &str)> =
        merge.conflicts.iter().map(|conflict| (conflict.title.as_str(), conflict.yours.as_str(), conflict.theirs.as_str())).collect();
    assert_eq!(lines, [("Its limits", "$7.00 a run", "$12.00 a run")]);
}

#[test]
fn conflict_markers_are_found() {
    assert!(has_conflict_markers("{\n<<<<<<< HEAD\n  \"a\": 1\n=======\n  \"a\": 2\n>>>>>>> sam\n}"));
    assert!(!has_conflict_markers("{ \"text\": \"<<<<<<< \" }"));
}
