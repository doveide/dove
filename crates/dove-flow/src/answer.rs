//! A flow a model writes, for Build with AI (137464): the compact form it
//! reads and writes ([`compact`]), what dove knows that it can't guess
//! ([`Known`]: your models, your MCP servers), reading its answer ([`read`])
//! and asking again with what is wrong ([`build`]).
//!
//! Reading is lenient where nothing can go wrong: a node's kind written as
//! an object, a model written by its name or with a dot for a dash, a wire
//! without its kind (it always follows from its ports), an MCP grant as a
//! list of servers, a node without a place, comments and trailing commas,
//! fields dove doesn't know. It is strict where a wrong flow would run: a
//! model or MCP server you don't have, a wire that doesn't fit, a node that
//! doesn't read. What is wrong is said twice ([`Fault`]): for you, naming
//! nodes by their names, and for the model, with the ids it needs to fix it.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value as Json};

use crate::{
    FORMAT, VERSION,
    model::{Condition, Effort, Flow, Graph, McpGrants, Node, NodeKind, Swarm, SwarmId, Wire},
    ports,
    validate::{self, Severity, Target},
};

/// How many times a model is asked before its answer stands: the question
/// and two corrections.
pub const TRIES: usize = 3;

/// One line per node and wire: the flow as the model reads it, and the
/// shape it is asked to write (pretty JSON puts every coordinate on a line
/// of its own, and a whole flow written that way runs out of room).
pub fn compact(flow: &Flow) -> String {
    let file = crate::FlowFile { format: FORMAT.to_owned(), version: VERSION, flow: flow.clone() };
    let value = serde_json::to_value(&file).expect("a flow serializes");
    let mut out = String::new();
    write_object(&value, 0, false, &mut out);
    out
}

/// Layout-free semantic view of `flow` for `FlowOp` AI editing: strips `[x, y]`
/// canvas coordinates (`at`), wire waypoints (`via`), `comments`, `rev`, and
/// inferable `wire.kind` so the model spends tokens on topology and logic, not
/// pixels.
pub fn compact_semantic(flow: &Flow) -> String {
    let mut value = serde_json::to_value(flow).expect("a flow serializes");
    strip_layout(&mut value);
    let mut out = String::new();
    write_object(&value, 0, false, &mut out);
    out
}

fn strip_layout(value: &mut Json) {
    let Some(map) = value.as_object_mut() else { return };
    map.remove("rev");
    map.remove("template");
    if let Some(graph) = map.get_mut("graph") {
        strip_graph_layout(graph);
    }
    if let Some(swarms) = map.get_mut("swarms").and_then(Json::as_object_mut) {
        for swarm in swarms.values_mut() {
            if let Some(graph) = swarm.get_mut("graph") {
                strip_graph_layout(graph);
            }
        }
    }
}

fn strip_graph_layout(graph: &mut Json) {
    let Some(map) = graph.as_object_mut() else { return };
    map.remove("comments");
    if let Some(nodes) = map.get_mut("nodes").and_then(Json::as_array_mut) {
        for node in nodes {
            if let Some(obj) = node.as_object_mut() {
                obj.remove("at");
                if obj.get("name").and_then(Json::as_str) == Some("") {
                    obj.remove("name");
                }
            }
        }
    }
    if let Some(wires) = map.get_mut("wires").and_then(Json::as_array_mut) {
        for wire in wires {
            if let Some(obj) = wire.as_object_mut() {
                obj.remove("via");
                obj.remove("kind");
            }
        }
    }
}

/// `value` one key a line; a graph, the swarms and each swarm likewise,
/// nodes and wires one a line, the rest on one line.
fn write_object(value: &Json, depth: usize, swarms: bool, out: &mut String) {
    let Json::Object(map) = value else {
        out.push_str(&value.to_string());
        return;
    };
    let pad = "  ".repeat(depth + 1);
    out.push_str("{\n");
    for (index, (key, item)) in map.iter().enumerate() {
        out.push_str(&pad);
        out.push_str(&Json::from(key.as_str()).to_string());
        out.push_str(": ");
        match (key.as_str(), item) {
            (_, Json::Object(_)) if swarms => write_object(item, depth + 1, false, out),
            ("graph", Json::Object(_)) => write_object(item, depth + 1, false, out),
            ("swarms", Json::Object(inner)) if !inner.is_empty() => write_object(item, depth + 1, true, out),
            ("nodes" | "wires" | "comments", Json::Array(items)) if !items.is_empty() => {
                out.push_str("[\n");
                let lines: Vec<String> = items.iter().map(|item| format!("{pad}  {item}")).collect();
                out.push_str(&lines.join(",\n"));
                out.push('\n');
                out.push_str(&pad);
                out.push(']');
            }
            _ => out.push_str(&item.to_string()),
        }
        if index + 1 < map.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str(&"  ".repeat(depth));
    out.push('}');
}

/// What dove knows that a model can't guess.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// The models the picker offers.
    pub models: Vec<KnownModel>,
    /// The roles that run on a model: `lead` and the selector it runs on.
    pub roles: Vec<(String, String)>,
    /// The MCP servers set up, with their tools' names; `None`: not known,
    /// so grants aren't checked.
    pub servers: Option<Vec<(String, Vec<String>)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnownModel {
    /// `provider/id`.
    pub selector: String,
    /// As the picker shows it: "Opus 5.5".
    pub name: String,
    /// "Anthropic".
    pub provider: String,
}

impl Known {
    /// The models, roles and MCP servers, as the model is told them.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        if !self.models.is_empty() {
            out.push_str("Models (an agent's or a check's \"model\": write the selector exactly, optionally with :low, :medium or :high; blank runs on the parent's):\n");
            for model in &self.models {
                out.push_str(&format!("- {}: {} ({})\n", model.selector, model.name, model.provider));
            }
            for (role, selector) in &self.roles {
                let name =
                    self.models.iter().find(|model| &model.selector == selector).map_or(selector.as_str(), |model| model.name.as_str());
                out.push_str(&format!("- @{role}: whatever runs as {role} (now {name})\n"));
            }
        }
        match &self.servers {
            Some(servers) if !servers.is_empty() => {
                out.push_str(
                    "MCP servers set up (an agent's \"tools\".\"mcp\": {\"<server>\": \"all\"} or {\"<server>\": [\"<tool>\", …]}):\n",
                );
                for (server, tools) in servers {
                    match tools.is_empty() {
                        true => out.push_str(&format!("- {server}\n")),
                        false => out.push_str(&format!("- {server}: {}\n", tools.join(", "))),
                    }
                }
            }
            Some(_) => out.push_str("No MCP servers are set up: give agents none.\n"),
            None => {}
        }
        out
    }

    /// The selector `written` means: itself when you have it (or it names a
    /// role), else the model whose selector, id or name it is written as
    /// (`anthropic/claude-opus-5.5`, `Opus 5.5`), its effort kept. `None`:
    /// no model of yours. Blank isn't asked: it is the parent's.
    pub fn model(&self, written: &str) -> Option<String> {
        let written = written.trim();
        if self.models.is_empty() {
            return Some(written.to_owned());
        }
        let (base, effort) = match written.rsplit_once(':') {
            Some((base, effort)) if serde_json::from_value::<Effort>(Json::from(effort)).is_ok() => (base, Some(effort)),
            _ => (written, None),
        };
        if let Some(role) = base.strip_prefix('@') {
            return self.roles.iter().any(|(known, _)| known == role).then(|| written.to_owned());
        }
        if self.models.iter().any(|model| model.selector == base) {
            return Some(written.to_owned());
        }
        let wanted = [key(base), key(base.split_once('/').map_or(base, |(_, id)| id))];
        let found = self.models.iter().find(|model| {
            let id = model.selector.split_once('/').map_or(model.selector.as_str(), |(_, id)| id);
            [key(&model.selector), key(id), key(&model.name)].iter().any(|known| !known.is_empty() && wanted.contains(known))
        })?;
        Some(match effort {
            Some(effort) => format!("{}:{effort}", found.selector),
            None => found.selector.clone(),
        })
    }
}

/// Letters and digits, lower case: `claude-opus-5.5` ~ `claude-opus-5-5`.
fn key(text: &str) -> String {
    text.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// Something wrong with an answer's flow.
#[derive(Clone, Debug, PartialEq)]
pub struct Fault {
    /// For you, nodes by their names: "‘Renamer’ has no role."
    pub says: String,
    /// For the model: the same with the ids and what is allowed.
    pub detail: String,
}

impl Fault {
    fn new(says: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { says: says.into(), detail: detail.into() }
    }
}

/// An answer, read.
#[derive(Clone, Debug)]
pub struct Answer {
    /// Its sentences before the flow, without ids.
    pub text: String,
    /// The flow, when it reads (it may still have `faults`).
    pub flow: Option<Flow>,
    /// Without a flow, why it doesn't read; with one, what it still gets
    /// wrong. None and no flow: the answer had no flow in it (a question).
    pub faults: Vec<Fault>,
}

/// Read `answer` (`cut_off`: it ran out of room) as a change to `before`.
pub fn read(answer: &str, cut_off: bool, before: &Flow, known: &Known) -> Answer {
    let Some((text_end, start)) = locate(answer) else {
        let faults = match cut_off {
            true => vec![cut()],
            false => Vec::new(),
        };
        return Answer { text: without_ids(answer.trim(), &[before]), flow: None, faults };
    };
    let text = without_ids(answer[..text_end].trim(), &[before]);
    let failed = |faults: Vec<Fault>| Answer { text: text.clone(), flow: None, faults };
    let mut value = match json(&answer[start..]) {
        Ok(value) => value,
        Err(error) if cut_off || error.is_eof() => return failed(vec![cut()]),
        Err(error) => {
            let error = error.to_string();
            return failed(vec![Fault::new("It isn't valid JSON.", format!("The flow isn't valid JSON: {error}."))]);
        }
    };
    if let Some(fault) = normalize(&mut value, before) {
        return failed(vec![fault]);
    }
    let faults = element_faults(&value);
    if !faults.is_empty() {
        return failed(faults);
    }
    let mut flow = match crate::parse(&value.to_string()) {
        Ok(flow) => flow,
        Err(error) => {
            let error = error.to_string();
            let says = format!("The flow {}.", plain(error.trim_start_matches("The flow file is damaged: ")));
            return failed(vec![Fault::new(says, error)]);
        }
    };
    infer_kinds(&mut flow);
    let mut faults = check_models(&mut flow, before, known);
    faults.extend(check_servers(&mut flow, before, known));
    faults.extend(new_problems(before, &flow));
    let text = without_ids(answer[..text_end].trim(), &[before, &flow]);
    Answer { text, flow: Some(flow), faults }
}

pub(crate) fn cut() -> Fault {
    Fault::new(
        "The answer stopped before the flow's end.",
        "Your answer was cut off before the flow's end. Write it compactly: one line per node and wire, fields at their defaults left out, instructions short.",
    )
}

/// Ask for a flow until one reads without faults, at most [`TRIES`] times:
/// each time it doesn't, the answer and what is wrong with it go back.
/// `ask` gets the conversation so far (what is asked, what was answered,
/// …, what is asked) and gives the answer's text and whether it was cut
/// off. The last answer with a flow stands, faults and all.
pub fn build<E>(
    request: String,
    before: &Flow,
    known: &Known,
    mut ask: impl FnMut(&[String]) -> Result<(String, bool), E>,
) -> Result<Answer, E> {
    let mut turns = vec![request];
    let mut best: Option<Answer> = None;
    for tried in 1..=TRIES {
        let (text, cut_off) = ask(&turns)?;
        let answer = read(&text, cut_off, before, known);
        let done = answer.faults.is_empty() || tried == TRIES;
        let next = (!done).then(|| again(&answer.faults));
        if answer.flow.is_some() || best.is_none() {
            best = Some(answer);
        }
        let Some(next) = next else { break };
        turns.push(text);
        turns.push(next);
    }
    Ok(best.expect("asked at least once"))
}

/// What goes back to the model about its flow.
pub fn again(faults: &[Fault]) -> String {
    let mut text = String::from("That flow can't be used yet:\n");
    for fault in faults {
        text.push_str(&format!("- {}\n", fault.detail));
    }
    text.push_str(
        "Send the whole flow again, corrected, the same way: write one or two plain sentences for the user describing what the flow does \
         (do not mention fixing errors or earlier drafts), then the flow in one ```json block. One line per node and wire; leave out fields at their defaults.",
    );
    text
}

/// Why an answer's flow didn't go on the canvas, for you.
pub fn failure(faults: &[Fault]) -> String {
    match faults {
        [] => "No flow came with it, so nothing changed.".to_owned(),
        [fault] => format!("Its flow didn't read: {} Nothing changed.", lower(&fault.says)),
        [fault, rest @ ..] => {
            let more = if rest.len() == 1 { "one more problem".to_owned() } else { format!("{} more problems", rest.len()) };
            format!("Its flow didn't read: {} (and {more}). Nothing changed.", lower(fault.says.trim_end_matches('.')))
        }
    }
}

/// "The answer stopped…" → "the answer stopped…" after a colon; "IDA…" stays.
fn lower(text: &str) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && second.is_lowercase() => {
            first.to_lowercase().chain(text.chars().skip(1)).collect()
        }
        _ => text.to_owned(),
    }
}

/// What an applied flow still gets wrong, for you.
pub fn still(faults: &[Fault]) -> Option<String> {
    (!faults.is_empty()).then(|| format!("Still to fix: {}", faults.iter().map(|fault| fault.says.as_str()).collect::<Vec<_>>().join(" ")))
}

/// Where the flow starts: (where the sentences end, where its JSON
/// starts): the first code block whose body is an object, else the first
/// line that opens one.
fn locate(answer: &str) -> Option<(usize, usize)> {
    let mut at = 0;
    while let Some(found) = answer[at..].find("```") {
        let fence = at + found;
        let body = answer[fence..].find('\n').map_or(answer.len(), |end| fence + end + 1);
        let skipped = answer[body..].len() - answer[body..].trim_start().len();
        if answer[body + skipped..].starts_with('{') {
            return Some((fence, body + skipped));
        }
        at = fence + 3;
    }
    let mut line = 0;
    for text in answer.split_inclusive('\n') {
        if text.starts_with('{') {
            return Some((line, line));
        }
        line += text.len();
    }
    None
}

/// The first JSON value in `text` (what follows it, the closing fence and
/// any words, is left), strictly, else without comments and trailing commas.
fn json(text: &str) -> Result<Json, serde_json::Error> {
    let first =
        |text: &str| serde_json::Deserializer::from_str(text).into_iter::<Json>().next().unwrap_or_else(|| serde_json::from_str(""));
    first(text).or_else(|_| first(&loosen(text)))
}

/// `text` without `//` and `/* */` comments and commas before `}` or `]`,
/// strings left as they are.
fn loosen(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut string = false;
    while let Some(c) = chars.next() {
        if string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            ',' => {
                let rest: String = chars.clone().take_while(|c| c.is_whitespace() || *c == '}' || *c == ']').collect();
                if !rest.trim_start().starts_with(['}', ']']) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Shapes the model writes that mean one thing, as the file writes them.
/// `Some`: it isn't a flow at all.
fn normalize(value: &mut Json, before: &Flow) -> Option<Fault> {
    if value.get("graph").is_none()
        && let Some(inner) = value.get_mut("flow").filter(|inner| inner.is_object()).map(Json::take)
    {
        *value = inner;
    }
    let Json::Object(root) = value else { return Some(Fault::new("It isn't a flow.", "The JSON isn't a flow object.")) };
    if !root.contains_key("graph") && root.contains_key("nodes") {
        let mut graph = Map::new();
        for key in ["nodes", "wires", "comments"] {
            if let Some(item) = root.remove(key) {
                graph.insert(key.to_owned(), item);
            }
        }
        root.insert("graph".to_owned(), Json::Object(graph));
    }
    match root.get("format").and_then(Json::as_str) {
        None => {
            root.insert("format".to_owned(), Json::from(FORMAT));
        }
        Some(FORMAT) => {}
        Some(_) => return Some(Fault::new("It isn't a dove flow.", format!("\"format\" must be \"{FORMAT}\"."))),
    }
    if root.get("version").and_then(Json::as_u64).is_none_or(|version| version > u64::from(VERSION)) {
        root.insert("version".to_owned(), Json::from(VERSION));
    }
    root.entry("id").or_insert_with(|| Json::from(before.id.as_str()));
    root.entry("name").or_insert_with(|| Json::from(before.name.as_str()));
    if !root.get("graph").is_some_and(Json::is_object) {
        return Some(Fault::new("It has no nodes.", "The flow has no \"graph\" with \"nodes\" and \"wires\"."));
    }
    for graph in graphs_mut(root) {
        normalize_graph(graph);
    }
    None
}

/// The top graph and each swarm's.
fn graphs_mut(root: &mut Map<String, Json>) -> Vec<&mut Map<String, Json>> {
    let mut graphs = Vec::new();
    let (mut top, mut swarms) = (None, None);
    for (key, item) in root.iter_mut() {
        match key.as_str() {
            "graph" => top = item.as_object_mut(),
            "swarms" => swarms = item.as_object_mut(),
            _ => {}
        }
    }
    graphs.extend(top);
    for swarm in swarms.into_iter().flat_map(|swarms| swarms.values_mut()) {
        graphs.extend(swarm.get_mut("graph").and_then(Json::as_object_mut));
    }
    graphs
}

fn graphs(root: &Json) -> Vec<&Json> {
    let mut graphs: Vec<&Json> = root.get("graph").into_iter().collect();
    if let Some(Json::Object(swarms)) = root.get("swarms") {
        graphs.extend(swarms.values().filter_map(|swarm| swarm.get("graph")));
    }
    graphs
}

fn normalize_graph(graph: &mut Map<String, Json>) {
    for key in ["nodes", "wires"] {
        if graph.get(key).is_none_or(Json::is_null) {
            graph.insert(key.to_owned(), Json::Array(Vec::new()));
        }
    }
    let nodes = graph.get_mut("nodes").and_then(Json::as_array_mut).map(std::mem::take).unwrap_or_default();
    let mut right = nodes
        .iter()
        .filter_map(|node| node.get("at").and_then(|at| at.get(0)).and_then(Json::as_f64))
        .fold(None, |most: Option<f64>, x| Some(most.map_or(x, |most| most.max(x))));
    let nodes = nodes
        .into_iter()
        .map(|mut node| {
            if let Json::Object(fields) = &mut node {
                // `"kind": {"kind": "agent", "role": …}`: the kind's fields are the node's.
                if let Some(Json::Object(kind)) = fields.get("kind").cloned() {
                    let tag = kind.get("kind").or_else(|| kind.get("type")).cloned();
                    fields.remove("kind");
                    for (key, item) in kind {
                        if key != "kind" && key != "type" {
                            fields.entry(key).or_insert(item);
                        }
                    }
                    fields.extend(tag.map(|tag| ("kind".to_owned(), tag)));
                }
                if !fields.contains_key("kind")
                    && let Some(tag) = fields.remove("type")
                {
                    fields.insert("kind".to_owned(), tag);
                }
                match fields.get("at") {
                    Some(Json::Object(at)) => {
                        let at =
                            Json::Array(vec![at.get("x").cloned().unwrap_or(Json::from(0)), at.get("y").cloned().unwrap_or(Json::from(0))]);
                        fields.insert("at".to_owned(), at);
                    }
                    Some(Json::Array(_)) => {}
                    _ => {
                        let x = right.map_or(0., |x| x + 280.);
                        right = Some(x);
                        fields.insert("at".to_owned(), Json::from(vec![x, 0.]));
                    }
                }
                // `"mcp": ["ida"]`: every tool of each.
                let grants: Option<Map<String, Json>> = match fields.get("tools").and_then(|tools| tools.get("mcp")) {
                    Some(Json::Array(servers)) => {
                        Some(servers.iter().filter_map(Json::as_str).map(|server| (server.to_owned(), Json::from("all"))).collect())
                    }
                    _ => None,
                };
                if let Some(grants) = grants
                    && let Some(Json::Object(tools)) = fields.get_mut("tools")
                {
                    tools.insert("mcp".to_owned(), Json::Object(grants));
                }
            }
            node
        })
        .collect();
    graph.insert("nodes".to_owned(), Json::Array(nodes));
    if let Some(Json::Array(wires)) = graph.get_mut("wires") {
        for wire in wires.iter_mut().filter_map(Json::as_object_mut) {
            for end in ["from", "to"] {
                // `"from": "n1.then"`.
                let split = wire
                    .get(end)
                    .and_then(Json::as_str)
                    .and_then(|text| text.split_once('.'))
                    .map(|(node, port)| serde_json::json!({ "node": node, "port": port }));
                if let Some(split) = split {
                    wire.insert(end.to_owned(), split);
                }
            }
            // Any kind will do: it follows from the ports ([`infer_kinds`]).
            if !wire.get("kind").is_some_and(Json::is_string) {
                wire.insert("kind".to_owned(), Json::from("runsNext"));
            }
        }
    }
}

/// Each node and wire that doesn't read, by itself, so the fault can say which.
fn element_faults(root: &Json) -> Vec<Fault> {
    let mut faults = Vec::new();
    for graph in graphs(root) {
        let nodes = graph.get("nodes").and_then(Json::as_array).map_or(&[][..], Vec::as_slice);
        for node in nodes {
            if let Err(error) = serde_json::from_value::<Node>(node.clone()) {
                let error = without_place(&error.to_string());
                let id = node.get("id").and_then(Json::as_str).unwrap_or("(no id)");
                faults.push(Fault::new(
                    format!("{} {}.", capital(&who(node)), plain(&error)),
                    format!("Node {id} ({}): {error}.", who(node)),
                ));
            }
        }
        let wires = graph.get("wires").and_then(Json::as_array).map_or(&[][..], Vec::as_slice);
        for wire in wires {
            if let Err(error) = serde_json::from_value::<Wire>(wire.clone()) {
                let error = without_place(&error.to_string());
                let id = wire.get("id").and_then(Json::as_str).unwrap_or("(no id)");
                let end = |end: &str| {
                    let node = wire.get(end).and_then(|end| end.get("node")).and_then(Json::as_str);
                    nodes
                        .iter()
                        .find(|found| found.get("id").and_then(Json::as_str) == node)
                        .map_or_else(|| "a node that isn't there".to_owned(), who)
                };
                let says = format!("The wire from {} to {} {}.", end("from"), end("to"), plain(&error));
                faults.push(Fault::new(says, format!("Wire {id}: {error}.")));
            }
        }
    }
    faults
}

/// What a node is called before it reads: its name, role or title, else
/// its kind ("a run command node").
fn who(node: &Json) -> String {
    let field = |key: &str| node.get(key).and_then(Json::as_str).map(str::trim).filter(|text| !text.is_empty());
    match field("name").or_else(|| field("role")).or_else(|| field("title")) {
        Some(name) => format!("‘{name}’"),
        None => match field("kind") {
            Some(kind) => format!("a {} node", words(kind)),
            None => "a node".to_owned(),
        },
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// `budgetPerTask` → "budget per task".
fn words(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push(' ');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// A serde error without "at line 1 column 80".
fn without_place(error: &str) -> String {
    error.find(" at line ").map_or(error, |at| &error[..at]).to_owned()
}

/// A serde error in plain words, after what it is about: "has no role".
fn plain(error: &str) -> String {
    let error = without_place(error);
    if let Some(field) = error.strip_prefix("missing field `").and_then(|rest| rest.strip_suffix('`')) {
        return format!("has no {}", words(field));
    }
    if let Some((what, _)) = error.strip_prefix("unknown variant `").and_then(|rest| rest.split_once('`')) {
        return format!("has “{what}”, which dove doesn't know");
    }
    format!("doesn't read ({error})")
}

/// Every wire's kind from its ports, where they fit (the model may write
/// none, or the wrong one: the file stores it only to be read).
fn infer_kinds(flow: &mut Flow) {
    let kinds = |graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>| -> Vec<Option<crate::model::WireKind>> {
        graph
            .wires
            .iter()
            .map(|wire| {
                let port = |end: &crate::model::PortRef| graph.node(&end.node).and_then(|node| ports::find(&node.kind, swarms, &end.port));
                ports::infer(&port(&wire.from)?, &port(&wire.to)?)
            })
            .collect()
    };
    let set = |graph: &mut Graph, kinds: Vec<Option<crate::model::WireKind>>| {
        for (wire, kind) in graph.wires.iter_mut().zip(kinds) {
            wire.kind = kind.unwrap_or(wire.kind);
        }
    };
    let top = kinds(&flow.graph, &flow.swarms);
    set(&mut flow.graph, top);
    let ids: Vec<SwarmId> = flow.swarms.keys().cloned().collect();
    for id in ids {
        let inner = kinds(&flow.swarms[&id].graph, &flow.swarms);
        if let Some(swarm) = flow.swarms.get_mut(&id) {
            set(&mut swarm.graph, inner);
        }
    }
}

/// The graph a node of `before` with this id was in, by swarm.
fn before_node<'a>(before: &'a Flow, scope: Option<&SwarmId>, node: &Node) -> Option<&'a Node> {
    let graph = match scope {
        None => Some(&before.graph),
        Some(id) => before.swarms.get(id).map(|swarm| &swarm.graph),
    };
    graph?.node(&node.id)
}

/// Each graph of `flow` with its swarm, mutably.
fn scopes_mut(flow: &mut Flow) -> Vec<(Option<SwarmId>, &mut Graph)> {
    let mut scopes = vec![(None, &mut flow.graph)];
    scopes.extend(flow.swarms.iter_mut().map(|(id, swarm)| (Some(id.clone()), &mut swarm.graph)));
    scopes
}

/// A node's name as the canvas shows it (agents and checks only here).
fn title(node: &Node) -> String {
    validate::node_title(node, &BTreeMap::new())
}

/// The models of new and changed agents and checks, written as dove knows
/// them; a model you don't have is a fault.
pub(crate) fn check_models(flow: &mut Flow, before: &Flow, known: &Known) -> Vec<Fault> {
    let mut faults = Vec::new();
    for (scope, graph) in scopes_mut(flow) {
        for node in &mut graph.nodes {
            let was = before_node(before, scope.as_ref(), node).and_then(|was| model_of(&was.kind).map(str::to_owned));
            let name = title(node);
            let id = node.id.clone();
            let Some(model) = model_mut(&mut node.kind) else { continue };
            if model.trim().is_empty() || was.as_deref() == Some(model.as_str()) {
                continue;
            }
            match known.model(model) {
                Some(selector) => *model = selector,
                None => faults.push(Fault::new(
                    format!("‘{name}’ runs on “{model}”, which isn't one of your models."),
                    format!("Node {id} (‘{name}’) runs on \"{model}\", which isn't one of the user's models: use a selector from the list of models, or a role."),
                )),
            }
        }
    }
    faults
}

fn model_of(kind: &NodeKind) -> Option<&str> {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => Some(&agent.model),
        NodeKind::Branch { condition: Condition::Judge { model, .. } } => Some(model),
        _ => None,
    }
}

fn model_mut(kind: &mut NodeKind) -> Option<&mut String> {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => Some(&mut agent.model),
        NodeKind::Branch { condition: Condition::Judge { model, .. } } => Some(model),
        _ => None,
    }
}

/// New and changed agents' MCP grants, by the names the servers are set up
/// under (`IDA` → `ida`); a server that isn't set up is a fault.
pub(crate) fn check_servers(flow: &mut Flow, before: &Flow, known: &Known) -> Vec<Fault> {
    let Some(servers) = &known.servers else { return Vec::new() };
    let mut faults = Vec::new();
    let list = servers.iter().map(|(server, _)| server.as_str()).collect::<Vec<_>>().join(", ");
    for (scope, graph) in scopes_mut(flow) {
        for node in &mut graph.nodes {
            let was = before_node(before, scope.as_ref(), node).and_then(|was| was.kind.agent()).map(|agent| agent.tools.mcp.clone());
            let name = title(node);
            let id = node.id.clone();
            let (NodeKind::Agent(agent) | NodeKind::TeamLead(agent)) = &mut node.kind else { continue };
            let McpGrants::Some(grants) = &mut agent.tools.mcp else { continue };
            if was.as_ref() == Some(&McpGrants::Some(grants.clone())) {
                continue;
            }
            for (server, grant) in std::mem::take(grants) {
                let found = servers.iter().find(|(known, _)| *known == server || known.eq_ignore_ascii_case(&server));
                match found {
                    Some((known, _)) => {
                        grants.insert(known.clone(), grant);
                    }
                    None => {
                        let set_up = if list.is_empty() { "none are set up".to_owned() } else { format!("the servers set up are {list}") };
                        faults.push(Fault::new(
                            format!("‘{name}’ gets the MCP server “{server}”, which isn't set up."),
                            format!("Node {id} (‘{name}’) gets the MCP server \"{server}\", which isn't set up: {set_up}."),
                        ));
                        grants.insert(server, grant);
                    }
                }
            }
        }
    }
    faults
}

/// The errors `after` has that `before` didn't.
pub(crate) fn new_problems(before: &Flow, after: &Flow) -> Vec<Fault> {
    let had: HashSet<String> = validate::validate(before)
        .into_iter()
        .filter(|problem| problem.severity == Severity::Error)
        .map(|problem| problem.message)
        .collect();
    validate::validate(after)
        .into_iter()
        .filter(|problem| problem.severity == Severity::Error && !had.contains(&problem.message))
        .map(|problem| {
            let at: Vec<String> = problem
                .at
                .iter()
                .filter_map(|target| match target {
                    Target::Node { node, .. } => Some(format!("node {node}")),
                    Target::Wire { wire, .. } => Some(format!("wire {wire}")),
                    Target::Flow => None,
                })
                .collect();
            let detail = match at.is_empty() {
                true => problem.message.clone(),
                false => format!("{} ({})", problem.message, at.join(", ")),
            };
            Fault::new(problem.message, detail)
        })
        .collect()
}

/// `text` without the ids of `flows`' nodes and wires: "(n2)" goes, a
/// generated id said bare ("n2") becomes the node's name.
pub fn without_ids(text: &str, flows: &[&Flow]) -> String {
    let mut titles: HashMap<&str, String> = HashMap::new();
    let mut wires: HashSet<&str> = HashSet::new();
    for flow in flows {
        for graph in std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph)) {
            for node in &graph.nodes {
                titles.entry(node.id.as_str()).or_insert_with(|| validate::node_title(node, &flow.swarms));
            }
            wires.extend(graph.wires.iter().map(|wire| wire.id.as_str()));
        }
    }
    let is_id = |word: &str| titles.contains_key(word) || wires.contains(word);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        if let Some(close) = rest[open..].find(')').map(|close| open + close) {
            let inner = rest[open + 1..close].trim().trim_matches('`');
            let inner = ["node ", "wire ", "id "].iter().find_map(|word| inner.strip_prefix(word)).unwrap_or(inner).trim_matches('`');
            if is_id(inner) {
                out.push_str(rest[..open].trim_end_matches(' '));
                rest = &rest[close + 1..];
                continue;
            }
        }
        out.push_str(&rest[..=open]);
        rest = &rest[open + 1..];
    }
    out.push_str(rest);
    let generated = |word: &str| {
        let digits = word.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        !digits.is_empty() && digits.len() < word.len() && digits.bytes().all(|b| b.is_ascii_digit())
    };
    let mut named = String::with_capacity(out.len());
    let mut word = String::new();
    let flush = |word: &mut String, named: &mut String| {
        match titles.get(word.as_str()).filter(|_| generated(word)) {
            Some(title) => named.push_str(title),
            None => named.push_str(word),
        }
        word.clear();
    };
    for c in out.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            word.push(c);
        } else {
            flush(&mut word, &mut named);
            named.push(c);
        }
    }
    flush(&mut word, &mut named);
    named
}

#[cfg(test)]
mod tests;
