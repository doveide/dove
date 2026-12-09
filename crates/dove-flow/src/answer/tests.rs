use super::*;
use crate::model::{Builtin, FlowId, McpGrant, NodeId, WireId, WireKind};

/// The blank flow the user started from: On task → Orchestrator → Report to you.
fn before() -> Flow {
    let mut flow = crate::templates::template("blank").expect("the blank template");
    flow.id = FlowId::new("f1");
    flow.name = "IDA chain".into();
    flow
}

fn known() -> Known {
    let model =
        |selector: &str, name: &str, provider: &str| KnownModel { selector: selector.into(), name: name.into(), provider: provider.into() };
    Known {
        models: vec![
            model("anthropic/claude-opus-5-5", "Opus 5.5", "Anthropic"),
            model("anthropic/claude-haiku-5-5", "Haiku 5.5", "Anthropic"),
            model("openrouter/deepseek/deepseek-v4-pro", "DeepSeek V4 Pro", "OpenRouter"),
        ],
        roles: vec![("lead".into(), "anthropic/claude-opus-5-5".into())],
        servers: Some(vec![("ida".into(), vec!["decompile".into(), "get_function".into(), "xrefs_to".into()])]),
    }
}

/// What a capable model answered the user's request with under the old
/// prompt ("the \"kind\" object of a node"): each new node's kind as an
/// object, guessed model ids, MCP servers as a list, wires without their
/// kind or with the wrong one, a trailing comma, a comment, and a ``` inside
/// an agent's instructions. The old reader stopped at that ```, then at the
/// nested kinds: "It sent no flow".
const ANSWER: &str = r#"I built a three-agent chain: a DeepSeek controller drives IDA and hands the bare pseudocode to Opus 5.5, which works out what it does; a DeepSeek coder writes the code from that. I kept your trigger and report nodes, and swapped out the existing Orchestrator node (n2) and its wires. I guessed the model ids, "deepseek/deepseek-chat" and "anthropic/claude-opus-5.5", so check them against what you have available.

```json
{
  "format": "dove-flow",
  "version": 1,
  "id": "f1",
  "name": "IDA chain",
  "graph": {
    "nodes": [
      {"id": "n1", "at": [0, 30], "kind": "onPrompt"},
      {"id": "n4", "at": [240, 0], "name": "Controller", "kind": {"kind": "agent", "role": "Controller", "model": "deepseek/deepseek-chat", "purpose": "Drives IDA", "instructions": "With the IDA tools, rename functions and types and recover structs. Then send the function's pseudocode alone, in a ```c block, with no other context.", "tools": {"builtin": [], "mcp": ["ida"]}}},
      {"id": "n5", "at": [520, 0], "name": "Reverser", "kind": {"kind": "agent", "role": "Reverser", "model": "anthropic/claude-opus-5.5", "instructions": "You get only pseudocode. Work out what it does.", "noProjectFiles": true}},
      {"id": "n6", "at": [800, 0], "name": "Coder", "description": "Writes the code", "kind": {"kind": "agent", "role": "Coder", "model": "deepseek/deepseek-chat", "instructions": "Write the code the Reverser describes.", "tools": {"builtin": ["editFiles"]}, "temperature": 0.2}},
      {"id": "n3", "at": [1080, 30], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always"},
    ],
    "wires": [
      {"id": "w1", "kind": "runsNext", "from": {"node": "n1", "port": "then"}, "to": {"node": "n4", "port": "start"}},
      {"id": "w2", "kind": "handsWorkTo", "from": {"node": "n1", "port": "task"}, "to": {"node": "n4", "port": "task"}},
      {"id": "w5", "from": {"node": "n4", "port": "then"}, "to": {"node": "n5", "port": "start"}},
      {"id": "w6", "from": {"node": "n4", "port": "result"}, "to": {"node": "n5", "port": "inputs"}},
      {"id": "w7", "kind": "runsNext", "from": {"node": "n5", "port": "then"}, "to": {"node": "n6", "port": "start"}},
      // Opus's reading goes back to DeepSeek.
      {"id": "w8", "kind": "handsWorkTo", "from": {"node": "n5", "port": "result"}, "to": {"node": "n6", "port": "inputs"}},
      {"id": "w3", "kind": "runsNext", "from": "n6.then", "to": "n3.report"},
      {"id": "w4", "kind": "results", "from": {"node": "n6", "port": "result"}, "to": {"node": "n3", "port": "results"}}
    ]
  }
}
```
"#;

fn node<'a>(flow: &'a Flow, id: &str) -> &'a Node {
    flow.graph.node(&NodeId::new(id)).unwrap_or_else(|| panic!("node {id}"))
}

fn agent<'a>(flow: &'a Flow, id: &str) -> &'a crate::model::AgentNode {
    node(flow, id).kind.agent().unwrap_or_else(|| panic!("{id} is an agent"))
}

#[test]
fn the_users_answer_reads_and_only_its_guessed_models_are_wrong() {
    let answer = read(ANSWER, false, &before(), &known());
    let flow = answer.flow.expect("the flow reads");
    assert_eq!(
        answer.faults.iter().map(|fault| fault.says.as_str()).collect::<Vec<_>>(),
        [
            "‘Controller’ runs on “deepseek/deepseek-chat”, which isn't one of your models.",
            "‘Coder’ runs on “deepseek/deepseek-chat”, which isn't one of your models.",
        ]
    );
    assert!(answer.faults[0].detail.contains("Node n4"), "the model is told which node: {}", answer.faults[0].detail);
    assert_eq!(agent(&flow, "n5").model, "anthropic/claude-opus-5-5", "a dot for a dash is the same model");
    assert!(agent(&flow, "n5").no_project_files);
    assert_eq!(agent(&flow, "n4").tools.mcp, McpGrants::Some([("ida".to_owned(), McpGrant::All)].into()));
    assert!(agent(&flow, "n4").instructions.contains("in a ```c block, with no other context"), "the flow runs past a ``` in a string");
    assert_eq!(agent(&flow, "n6").tools.builtin, [Builtin::EditFiles].into());
    let kind = |id: &str| flow.graph.wire(&WireId::new(id)).map(|wire| wire.kind);
    assert_eq!([kind("w5"), kind("w6"), kind("w8")], [Some(WireKind::RunsNext), Some(WireKind::Results), Some(WireKind::Results)]);
}

#[test]
fn a_three_agent_answer_with_models_you_have_applies() {
    let answer = ANSWER.replace("deepseek/deepseek-chat", "DeepSeek V4 Pro");
    let answer = read(&answer, false, &before(), &known());
    assert_eq!(answer.faults, []);
    let flow = answer.flow.expect("the flow reads");
    assert_eq!(flow.graph.nodes.len(), 5);
    assert_eq!(agent(&flow, "n4").model, "openrouter/deepseek/deepseek-v4-pro", "a model by its name");
    assert!(flow.graph.node(&NodeId::new("n2")).is_none());
    assert_eq!(
        answer.text.lines().next().map(|line| line.contains("swapped out the existing Orchestrator node and its wires")),
        Some(true),
        "no ids in what you read: {}",
        answer.text
    );
}

#[test]
fn a_broken_answer_goes_back_with_its_faults_and_the_corrected_one_stands() {
    let fixed = ANSWER.replace("deepseek/deepseek-chat", "openrouter/deepseek/deepseek-v4-pro");
    let mut asked: Vec<Vec<String>> = Vec::new();
    let answer = build("Build it.".to_owned(), &before(), &known(), |turns| {
        asked.push(turns.to_vec());
        Ok::<_, ()>((if asked.len() == 1 { ANSWER.to_owned() } else { fixed.clone() }, false))
    })
    .expect("asked");
    assert_eq!(asked.len(), 2, "asked again once");
    let again = &asked[1];
    assert_eq!((again.len(), again[0].as_str(), again[1].as_str()), (3, "Build it.", ANSWER));
    assert!(
        again[2].contains("Node n4 (‘Controller’) runs on \"deepseek/deepseek-chat\", which isn't one of the user's models"),
        "{}",
        again[2]
    );
    assert_eq!(answer.faults, []);
    assert_eq!(answer.flow.map(|flow| agent(&flow, "n6").model.clone()).as_deref(), Some("openrouter/deepseek/deepseek-v4-pro"));
}

#[test]
fn an_answer_that_never_reads_says_why_without_ids() {
    let cut = &ANSWER[..ANSWER.find("\"w5\"").expect("a wire")];
    let mut tries = 0;
    let answer = build("Build it.".to_owned(), &before(), &known(), |_| {
        tries += 1;
        Ok::<_, ()>((cut.to_owned(), true))
    })
    .expect("asked");
    assert_eq!(tries, TRIES);
    assert!(answer.flow.is_none());
    assert_eq!(failure(&answer.faults), "Its flow didn't read: the answer stopped before the flow's end. Nothing changed.");

    let no_role = ANSWER
        .replace(r#""kind": "agent", "role": "Coder", "#, r#""kind": "agent", "#)
        .replace("deepseek/deepseek-chat", "DeepSeek V4 Pro");
    let answer = read(&no_role, false, &before(), &known());
    assert!(answer.flow.is_none());
    assert_eq!(failure(&answer.faults), "Its flow didn't read: ‘Coder’ has no role. Nothing changed.");
    assert!(answer.faults[0].detail.starts_with("Node n6 (‘Coder’): missing field `role`"), "{}", answer.faults[0].detail);
}

#[test]
fn a_wire_that_does_not_fit_is_a_fault_the_flow_did_not_have() {
    let answer = ANSWER
        .replace("deepseek/deepseek-chat", "DeepSeek V4 Pro")
        .replace(r#""to": {"node": "n5", "port": "start"}"#, r#""to": {"node": "n9", "port": "start"}"#);
    let answer = read(&answer, false, &before(), &known());
    assert!(answer.flow.is_some(), "it reads, and goes back to be fixed");
    assert!(
        answer
            .faults
            .iter()
            .any(|fault| fault.says == "A wire leads to a node that isn't there. Remove it." && fault.detail.contains("wire w5")),
        "{:?}",
        answer.faults
    );
}

#[test]
fn an_answer_without_a_flow_is_its_words() {
    let answer = read("Which IDA server do you use?", false, &before(), &known());
    assert_eq!((answer.text.as_str(), answer.flow.is_none(), answer.faults.len()), ("Which IDA server do you use?", true, 0));
}

#[test]
fn models_are_found_by_selector_id_name_and_role() {
    let known = known();
    assert_eq!(known.model("anthropic/claude-opus-5-5").as_deref(), Some("anthropic/claude-opus-5-5"));
    assert_eq!(known.model("anthropic/claude-opus-5.5:high").as_deref(), Some("anthropic/claude-opus-5-5:high"));
    assert_eq!(known.model("Opus 5.5").as_deref(), Some("anthropic/claude-opus-5-5"));
    assert_eq!(known.model("deepseek/deepseek-v4-pro").as_deref(), Some("openrouter/deepseek/deepseek-v4-pro"));
    assert_eq!(known.model("@lead").as_deref(), Some("@lead"));
    assert_eq!(known.model("@coder"), None);
    assert_eq!(known.model("deepseek/deepseek-chat"), None);
}

#[test]
fn a_compact_flow_is_one_line_a_node_and_reads_back() {
    let flow = crate::gallery::gallery("reverse-a-function").expect("the gallery flow");
    let text = compact(&flow);
    assert_eq!(crate::parse(&text), Ok(flow.clone()));
    for node in &flow.graph.nodes {
        let line = text.lines().find(|line| line.contains(&format!("\"id\":\"{}\"", node.id))).expect("the node's line");
        assert!(line.trim_end_matches(',').trim().ends_with('}'), "{line}");
    }
    assert!(text.lines().count() < flow.graph.nodes.len() + flow.graph.wires.len() + 30);
}

#[test]
fn ids_give_way_to_names() {
    let after = read(&ANSWER.replace("deepseek/deepseek-chat", "DeepSeek V4 Pro"), false, &before(), &known()).flow.expect("the flow");
    assert_eq!(
        without_ids("Swapped out the Orchestrator node (n2) and wire (`w3`); n4 hands n5 the pseudocode (see n2).", &[&before(), &after]),
        "Swapped out the Orchestrator node and wire; Controller hands Reverser the pseudocode (see Orchestrator).",
    );
}
