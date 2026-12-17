use super::*;
use crate::model::{NodeId, PortId, PortRef, WireId};

fn solo() -> Flow {
    crate::templates::template("solo-reviewer").unwrap()
}

fn agent_mut<'a>(flow: &'a mut Flow, id: &str) -> &'a mut AgentNode {
    let node = flow.graph.nodes.iter_mut().find(|node| node.id.as_str() == id).unwrap();
    match &mut node.kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => agent,
        _ => panic!("not an agent"),
    }
}

#[test]
fn models_read_as_people_say_them() {
    assert_eq!(model_label("anthropic/claude-opus-5-5"), "Opus 5.5");
    assert_eq!(model_label("anthropic/claude-haiku-5:low"), "Haiku 5");
    assert_eq!(model_label("deepseek/deepseek-v4"), "DeepSeek V4");
    assert_eq!(model_label("openai/gpt-5"), "GPT 5");
    assert_eq!(model_label("@runner"), "Tester's model");
    assert_eq!(model_label(""), "the lead's model");
}

/// Moving a node isn't a change; a new model is, on its node, with what it was.
#[test]
fn a_model_change_says_what_it_was() {
    let old = solo();
    let mut new = old.clone();
    new.graph.nodes[2].at = [1.0, 2.0];
    new.rev += 3;
    assert!(diff(&old, &new, &model_label).is_empty());
    assert!(same(&old, &new));
    agent_mut(&mut new, "n3").model = "anthropic/claude-opus-5-5".into();
    let got = diff(&old, &new, &model_label);
    assert_eq!(got.changes, [Change::new(Mark::Changed, "Reviewer uses Opus 5.5", "was Reviewer's model")]);
    assert_eq!(got.nodes.get(&NodeId::new("n3")), Some(&Mark::Changed));
    assert_eq!(got.nodes.len(), 1);
}

/// Added first, then removed, then changed; the version's line is the
/// first two, the second's verb lowercased.
#[test]
fn added_removed_and_changed_in_order() {
    let old = solo();
    let mut new = old.clone();
    // Reviewer may ask Solo; the branch goes, with its wires.
    new.graph.wires.push(Wire {
        id: WireId::new("w99"),
        kind: WireKind::HandsWorkTo,
        from: PortRef { node: NodeId::new("n3"), port: PortId::new("hands") },
        to: PortRef { node: NodeId::new("n2"), port: PortId::new("task") },
        ..old.graph.wires[0].clone()
    });
    new.graph.nodes.retain(|node| node.id.as_str() != "n4");
    new.graph.wires.retain(|wire| wire.from.node.as_str() != "n4" && wire.to.node.as_str() != "n4");
    agent_mut(&mut new, "n2").purpose = "Does it all.".into();
    let got = diff(&old, &new, &model_label);
    let titles: Vec<&str> = got.changes.iter().map(|change| change.title.as_str()).collect();
    assert_eq!(titles, ["Reviewer can ask Solo", "Removed Check", "Solo's job changed"]);
    assert_eq!(summary(&got.changes), "Reviewer can ask Solo; removed Check and 1 more");
    assert_eq!(got.nodes.get(&NodeId::new("n4")), Some(&Mark::Removed));
    // The removed node is drawn again where it was, with its wires.
    let drawn = shown(&old, &new);
    assert!(drawn.graph.node(&NodeId::new("n4")).is_some());
    assert!(drawn.graph.wires.iter().any(|wire| wire.to.node.as_str() == "n4"));
}

#[test]
fn a_command_change_says_both_commands() {
    let mut old = solo();
    old.graph.nodes.push(Node {
        id: NodeId::new("t"),
        at: [0.0, 0.0],
        kind: NodeKind::RunCommand { title: "Run tests".into(), command: "cargo test".into(), timeout_secs: None },
        ..old.graph.nodes[0].clone()
    });
    let mut new = old.clone();
    if let NodeKind::RunCommand { command, .. } = &mut new.graph.nodes.last_mut().unwrap().kind {
        *command = "cargo test -p dove-re".into();
    }
    let got = diff(&old, &new, &model_label);
    assert_eq!(got.changes, [Change::new(Mark::Changed, "Run tests runs cargo test -p dove-re", "was cargo test")]);
    assert_eq!(summary(&[]), "No changes");
}

/// A check's judge on another model says both, by name; a blank judge is
/// the light model's, and a new question is its own line.
#[test]
fn a_checks_model_change_says_both_models() {
    let mut old = solo();
    old.graph.nodes.push(Node {
        id: NodeId::new("c"),
        at: [0.0, 0.0],
        name: "Enough?".into(),
        kind: NodeKind::Branch { condition: Condition::Judge { question: "Enough?".into(), model: "anthropic/claude-sonnet-5".into() } },
        ..old.graph.nodes[0].clone()
    });
    let judge = |flow: &mut Flow, question: &str, model: &str| {
        flow.graph.nodes.last_mut().unwrap().kind =
            NodeKind::Branch { condition: Condition::Judge { question: question.into(), model: model.into() } };
    };
    let mut new = old.clone();
    judge(&mut new, "Enough?", "anthropic/claude-haiku-5");
    let got = diff(&old, &new, &model_label);
    assert_eq!(got.changes, [Change::new(Mark::Changed, "Enough? uses Haiku 5", "was Sonnet 5")]);
    assert_eq!(got.nodes.get(&NodeId::new("c")), Some(&Mark::Changed));
    assert_eq!(summary(&got.changes), "Enough? uses Haiku 5 instead of Sonnet 5");
    judge(&mut new, "Done?", "");
    let got = diff(&old, &new, &model_label);
    assert_eq!(
        got.changes,
        [
            Change::new(Mark::Changed, "Enough? asks “Done?”", "was “Enough?”"),
            Change::new(Mark::Changed, "Enough? uses Tester's model", "was Sonnet 5"),
        ]
    );
}

/// A result goes by the name its agent returns it under.
#[test]
fn a_result_is_named_as_its_agent_returns_it() {
    let mut old = solo();
    agent_mut(&mut old, "n2").returns = Some(crate::model::Returns { ty: Default::default(), name: "explanation".into() });
    let mut new = old.clone();
    new.graph.wires.push(Wire {
        id: WireId::new("w99"),
        kind: WireKind::Results,
        from: PortRef { node: NodeId::new("n2"), port: PortId::new("result") },
        to: PortRef { node: NodeId::new("n5"), port: PortId::new("results") },
        retry: None,
        ask: None,
        ..old.graph.wires[0].clone()
    });
    let got = diff(&old, &new, &model_label);
    assert_eq!(got.changes, [Change::new(Mark::Added, "Report to you gets the explanation", "from Solo")]);
    assert_eq!(diff(&new, &old, &model_label).changes[0].title, "Report to you no longer gets the explanation");
}

/// Wires are marked by their ends, not their ids: a wire taken out and
/// another added under its old id read as one removed and one added; their
/// nodes aren't marked themselves but are part of the change, and the
/// removed wire is drawn again under an id of its own.
#[test]
fn wires_are_marked_by_their_ends() {
    let old = solo();
    let mut new = old.clone();
    let gone = new.graph.wires.iter().position(|wire| wire.id.as_str() == "w4").unwrap();
    let was = new.graph.wires.remove(gone);
    let asks = Wire {
        id: WireId::new("w4"),
        kind: WireKind::HandsWorkTo,
        from: PortRef { node: NodeId::new("n3"), port: PortId::new("hands") },
        to: PortRef { node: NodeId::new("n2"), port: PortId::new("task") },
        retry: None,
        ask: Some(crate::model::Ask { purpose: "decompile more".into(), ..Default::default() }),
        ..was.clone()
    };
    let talk = Wire {
        id: WireId::new("w5"),
        kind: WireKind::CanTalk,
        from: PortRef { node: NodeId::new("n3"), port: PortId::new("talk") },
        to: PortRef { node: NodeId::new("n2"), port: PortId::new("talk") },
        retry: None,
        ask: None,
        ..was.clone()
    };
    let self_talk = Wire { to: PortRef { node: NodeId::new("n3"), port: PortId::new("talk") }, ..talk.clone() };
    new.graph.wires.push(asks.clone());
    let got = diff(&old, &new, &model_label);
    assert_eq!(got.wire(&asks), Some(Mark::Added));
    assert_eq!(got.wire(&was), Some(Mark::Removed));
    assert_eq!(got.wire(&old.graph.wires[0]), None);
    assert_eq!(wire_label(Mark::Added, &asks), "added: can ask for more");
    assert_eq!(wire_label(Mark::Added, &talk), "added: can talk");
    assert_eq!(wire_label(Mark::Added, &self_talk), "added: copies can talk");
    assert_eq!(wire_label(Mark::Removed, &was), "removed: result");
    assert!(got.nodes.is_empty(), "a node isn't changed by its wires: {:?}", got.nodes);
    assert!(got.touches(&NodeId::new("n2")) && got.touches(&NodeId::new("n3")));
    assert!(!got.touches(&NodeId::new("n5")));

    let drawn = shown(&old, &new);
    assert_eq!(drawn.graph.wires.len(), new.graph.wires.len() + 1);
    let back = drawn.graph.wires.last().unwrap();
    assert_eq!(wire_key(back), wire_key(&was));
    assert_ne!(back.id, asks.id);

    // A removed node's wires are removed with it.
    let mut without = old.clone();
    without.graph.nodes.retain(|node| node.id.as_str() != "n5");
    without.graph.wires.retain(|wire| wire.to.node.as_str() != "n5");
    let got = diff(&old, &without, &model_label);
    let into_report: Vec<_> = old.graph.wires.iter().filter(|wire| wire.to.node.as_str() == "n5").collect();
    assert!(!into_report.is_empty() && into_report.iter().all(|wire| got.wire(wire) == Some(Mark::Removed)));
    assert_eq!(got.changes.len(), 1, "{:?}", got.changes);
}
