//! "You and Sam both changed Reverse a function": a git conflict in a flow
//! file is solved change by change, not line by line. The flow is split into
//! items (each node, each wire, each of the flow's own fields); an item only
//! one side changed takes that side, one both changed the same way is kept,
//! and one both changed differently is a [`Conflict`] the user picks a side
//! of. Where a node sits never conflicts: yours wins. A node or wire each
//! side added under the same new id (each counted up to `n7`) is two
//! things, so both are kept.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as Json};

use crate::{
    LoadError,
    diff::{self, node_title},
    model::{Flow, Node, NodeId, NodeKind, WireId},
};

/// One item both sides changed differently.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    key: String,
    /// "Enough?'s model", "Run tests command", "Reverser can ask Analyst".
    pub title: String,
    /// "Haiku 5"; "removed" when your side removed it.
    pub yours: String,
    pub theirs: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Yours,
    Theirs,
}

/// A three-way merge waiting for the conflicts' picks.
#[derive(Clone, Debug)]
pub struct Merge {
    /// Every item, the conflicting ones still yours.
    items: Vec<(String, Option<Json>)>,
    theirs: BTreeMap<String, Option<Json>>,
    base: Json,
    pub conflicts: Vec<Conflict>,
}

/// `base`, `yours` and `theirs` → the merge, with what conflicts.
/// `model_name` names model selectors for the conflict lines.
pub fn merge(base: &Flow, yours: &Flow, theirs: &Flow, model_name: &dyn Fn(&str) -> String) -> Merge {
    let theirs = apart(base, yours, theirs);
    merge_items(items(base), yours, &theirs, model_name)
}

/// [`merge`] of a flow file both sides added (git has no base side): what
/// both have differently is a conflict (one id is one node here: both
/// started from the same flow).
pub fn merge_added(yours: &Flow, theirs: &Flow, model_name: &dyn Fn(&str) -> String) -> Merge {
    merge_items(Vec::new(), yours, theirs, model_name)
}

fn merge_items(b: Vec<(String, Json)>, yours: &Flow, theirs: &Flow, model_name: &dyn Fn(&str) -> String) -> Merge {
    let (y, t) = (items(yours), items(theirs));
    let mut keys: Vec<String> = y.iter().map(|(key, _)| key.clone()).collect();
    for (key, _) in t.iter().chain(b.iter()) {
        if !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    let find = |list: &[(String, Json)], key: &str| list.iter().find(|(k, _)| k == key).map(|(_, value)| value.clone());
    let mut merged = Vec::new();
    let mut theirs_items = BTreeMap::new();
    let mut conflicts = Vec::new();
    for key in keys {
        let (base_value, yours_value, theirs_value) = (find(&b, &key), find(&y, &key), find(&t, &key));
        // Compared without where nodes sit: a move alone is never a change
        // to merge, and yours wins.
        let (b_, y_, t_) = (unplaced(&base_value), unplaced(&yours_value), unplaced(&theirs_value));
        let value = if y_ == t_ || t_ == b_ {
            yours_value
        } else if y_ == b_ {
            placed_like(theirs_value, &yours_value)
        } else {
            conflicts.push(conflict(&key, yours, theirs, &yours_value, &theirs_value, model_name));
            theirs_items.insert(key.clone(), theirs_value);
            yours_value
        };
        merged.push((key, value));
    }
    Merge { items: merged, theirs: theirs_items, base: serde_json::to_value(yours).unwrap_or(Json::Null), conflicts }
}

/// `theirs`' changes since `base` made on `yours` too (Build with AI's
/// answer to a flow you edited while it thought; the flow's file changed on
/// disk under your unsaved edits); `None` when one item changed on both
/// sides differently.
pub fn onto(base: &Flow, yours: &Flow, theirs: &Flow) -> Option<Flow> {
    let merge = merge(base, yours, theirs, &|selector| selector.to_owned());
    if !merge.conflicts.is_empty() {
        return None;
    }
    merge.resolve(&[]).ok()
}

impl Merge {
    /// The merged flow with `picks` (one per conflict, in order; missing:
    /// yours).
    pub fn resolve(&self, picks: &[Side]) -> Result<Flow, LoadError> {
        let theirs: BTreeSet<&str> = self
            .conflicts
            .iter()
            .zip(picks)
            .filter(|(_, side)| **side == Side::Theirs)
            .map(|(conflict, _)| conflict.key.as_str())
            .collect();
        let mut nodes = Vec::new();
        let mut wires = Vec::new();
        let mut value = self.base.clone();
        let graph_extra = value.get("graph").cloned().unwrap_or(Json::Null);
        let object = value.as_object_mut().ok_or(LoadError::NotAFlow)?;
        let mut graph = graph_extra.as_object().cloned().unwrap_or_default();
        for (key, item) in &self.items {
            let item = if theirs.contains(key.as_str()) { self.theirs.get(key).cloned().flatten() } else { item.clone() };
            let (kind, name) = key.split_once(':').unwrap_or(("", key));
            match (kind, item) {
                ("node", Some(item)) => nodes.push(item),
                ("wire", Some(item)) => wires.push(item),
                ("graph", Some(item)) => {
                    graph.insert(name.to_owned(), item);
                }
                ("graph", None) => {
                    graph.remove(name);
                }
                ("flow", Some(item)) => {
                    object.insert(name.to_owned(), item);
                }
                ("flow", None) => {
                    object.remove(name);
                }
                _ => {}
            }
        }
        graph.insert("nodes".into(), Json::Array(nodes));
        graph.insert("wires".into(), Json::Array(wires));
        object.insert("graph".into(), Json::Object(graph));
        let mut flow: Flow = serde_json::from_value(value).map_err(|error| LoadError::Json(error.to_string()))?;
        // Wires to a node that is gone go with it.
        let ids: BTreeSet<_> = flow.graph.nodes.iter().map(|node| node.id.clone()).collect();
        flow.graph.wires.retain(|wire| ids.contains(&wire.from.node) && ids.contains(&wire.to.node));
        Ok(flow)
    }
}

/// `theirs` with each node and wire it added under an id you also added,
/// with other content, given an id of its own (and its wires following
/// its node), so the merge keeps both instead of one in the other's place.
fn apart(base: &Flow, yours: &Flow, theirs: &Flow) -> Flow {
    fn json(value: &impl serde::Serialize) -> Json {
        serde_json::to_value(value).unwrap_or(Json::Null)
    }
    let differ = |mine: Json, other: Json| unplaced(&Some(mine)) != unplaced(&Some(other));
    let mut theirs = theirs.clone();
    let all = [base, yours, &theirs];
    let mut used: BTreeSet<String> = all.iter().flat_map(|flow| flow.graph.nodes.iter().map(|node| node.id.to_string())).collect();
    let mut used_wires: BTreeSet<String> = all.iter().flat_map(|flow| flow.graph.wires.iter().map(|wire| wire.id.to_string())).collect();
    let mut renamed: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for node in &mut theirs.graph.nodes {
        let both = base.graph.node(&node.id).is_none() && yours.graph.node(&node.id).is_some_and(|mine| differ(json(mine), json(&*node)));
        if both {
            let fresh = NodeId::new(fresh_id(node.id.as_str(), &mut used));
            renamed.insert(std::mem::replace(&mut node.id, fresh.clone()), fresh);
        }
    }
    for wire in &mut theirs.graph.wires {
        for end in [&mut wire.from, &mut wire.to] {
            if let Some(id) = renamed.get(&end.node) {
                end.node = id.clone();
            }
        }
        let both = base.graph.wire(&wire.id).is_none() && yours.graph.wire(&wire.id).is_some_and(|mine| differ(json(mine), json(&*wire)));
        if both {
            wire.id = WireId::new(fresh_id(wire.id.as_str(), &mut used_wires));
        }
    }
    theirs
}

/// `n7` → the first of `n1`, `n2`… not in `used` (taken now).
fn fresh_id(id: &str, used: &mut BTreeSet<String>) -> String {
    let prefix = id.trim_end_matches(|c: char| c.is_ascii_digit());
    let fresh = (1..).map(|n| format!("{prefix}{n}")).find(|id| !used.contains(id)).unwrap_or_default();
    used.insert(fresh.clone());
    fresh
}

/// The flow as items: `node:<id>`, `wire:<id>`, `graph:<field>` (beyond
/// nodes and wires) and `flow:<field>` (id and rev aside).
fn items(flow: &Flow) -> Vec<(String, Json)> {
    let mut out = Vec::new();
    let Ok(Json::Object(object)) = serde_json::to_value(flow) else { return out };
    for (key, value) in object {
        match key.as_str() {
            "id" | "rev" => {}
            "graph" => {
                let Json::Object(graph) = value else { continue };
                for (field, value) in graph {
                    match (field.as_str(), value) {
                        ("nodes", Json::Array(nodes)) => out.extend(nodes.into_iter().map(|node| (format!("node:{}", id_of(&node)), node))),
                        ("wires", Json::Array(wires)) => out.extend(wires.into_iter().map(|wire| (format!("wire:{}", id_of(&wire)), wire))),
                        (field, value) => out.push((format!("graph:{field}"), value)),
                    }
                }
            }
            _ => out.push((format!("flow:{key}"), value)),
        }
    }
    out
}

fn id_of(value: &Json) -> String {
    value.get("id").and_then(Json::as_str).unwrap_or_default().to_owned()
}

/// An item without where it sits (a node's place, a wire's bends).
fn unplaced(value: &Option<Json>) -> Option<Json> {
    value.as_ref().map(|value| {
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            object.remove("at");
            object.remove("via");
        }
        value
    })
}

/// `theirs` where `yours` put it.
fn placed_like(theirs: Option<Json>, yours: &Option<Json>) -> Option<Json> {
    let mut theirs = theirs?;
    let Some(yours) = yours else { return Some(theirs) };
    if let (Some(object), Some(place)) = (theirs.as_object_mut(), yours.as_object()) {
        for field in ["at", "via"] {
            if let Some(value) = place.get(field) {
                object.insert(field.into(), value.clone());
            }
        }
    }
    Some(theirs)
}

fn conflict(key: &str, yours: &Flow, theirs: &Flow, y: &Option<Json>, t: &Option<Json>, model_name: &dyn Fn(&str) -> String) -> Conflict {
    let (kind, name) = key.split_once(':').unwrap_or(("", key));
    let node = |value: &Option<Json>| value.as_ref().and_then(|value| serde_json::from_value::<Node>(value.clone()).ok());
    let gone = "removed".to_owned();
    match kind {
        "node" => {
            let (a, b) = (node(y), node(t));
            let title_of = a.as_ref().or(b.as_ref()).map_or_else(|| name.to_owned(), node_title);
            match (&a, &b) {
                (Some(a), Some(b)) => match (&a.kind, &b.kind) {
                    (NodeKind::Agent(x) | NodeKind::TeamLead(x), NodeKind::Agent(z) | NodeKind::TeamLead(z)) if x.model != z.model => {
                        Conflict {
                            key: key.into(),
                            title: format!("{title_of}'s model"),
                            yours: model_name(&x.model),
                            theirs: model_name(&z.model),
                        }
                    }
                    (NodeKind::RunCommand { command: x, .. }, NodeKind::RunCommand { command: z, .. }) if x != z => {
                        Conflict { key: key.into(), title: format!("{title_of} command"), yours: x.clone(), theirs: z.clone() }
                    }
                    _ => {
                        // Theirs as a change from yours: "Enough? asks “…”".
                        let theirs_says = diff::summary(&diff::diff(&with_node(yours, a), &with_node(theirs, b), model_name).changes);
                        Conflict { key: key.into(), title: title_of, yours: "as it is".into(), theirs: theirs_says }
                    }
                },
                (None, Some(_)) => Conflict { key: key.into(), title: title_of, yours: gone, theirs: "changed".into() },
                (Some(_), None) => Conflict { key: key.into(), title: title_of, yours: "changed".into(), theirs: gone },
                (None, None) => Conflict { key: key.into(), title: title_of, yours: gone.clone(), theirs: gone },
            }
        }
        "wire" => {
            let words = |flow: &Flow, value: &Option<Json>| match value {
                None => gone.clone(),
                Some(value) => wire_words(flow, value),
            };
            let title = wire_title(yours, y).or_else(|| wire_title(theirs, t)).unwrap_or_else(|| "A wire".into());
            Conflict { key: key.into(), title, yours: words(yours, y), theirs: words(theirs, t) }
        }
        "flow" if name == "limits" => {
            let (y_words, t_words) = limits_words(y.as_ref(), t.as_ref());
            Conflict {
                key: key.into(),
                title: field_title(name),
                yours: y_words.unwrap_or_else(|| gone.clone()),
                theirs: t_words.unwrap_or(gone),
            }
        }
        _ => {
            let text = |value: &Option<Json>| match value {
                None => gone.clone(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => other.to_string(),
            };
            Conflict { key: key.into(), title: field_title(name), yours: text(y), theirs: text(t) }
        }
    }
}

/// Two sides' limits in words, only what differs: "$5.00 a run" against
/// "$12.00 a run", "16 agents at once", "2 deep".
fn limits_words(yours: Option<&Json>, theirs: Option<&Json>) -> (Option<String>, Option<String>) {
    let parts = |value: &Json| -> [String; 3] {
        let number = |key: &str| value.get(key).and_then(Json::as_f64);
        [
            number("budget").map_or_else(|| "no budget".to_owned(), |budget| format!("${budget:.2} a run")),
            number("maxAgents").map_or_else(|| "any number of agents".to_owned(), |max| format!("{max} agents at once")),
            number("maxDepth").map_or_else(|| "any depth".to_owned(), |max| format!("{max} deep")),
        ]
    };
    match (yours, theirs) {
        (Some(yours), Some(theirs)) => {
            let (a, b) = (parts(yours), parts(theirs));
            let differ: Vec<usize> = (0..3).filter(|&ix| a[ix] != b[ix]).collect();
            let words = |side: &[String; 3]| {
                let shown: Vec<&str> = if differ.is_empty() {
                    side.iter().map(String::as_str).collect()
                } else {
                    differ.iter().map(|&ix| side[ix].as_str()).collect()
                };
                shown.join(", ")
            };
            (Some(words(&a)), Some(words(&b)))
        }
        (yours, theirs) => (yours.map(|value| parts(value).join(", ")), theirs.map(|value| parts(value).join(", "))),
    }
}

fn with_node(flow: &Flow, node: &Node) -> Flow {
    let mut flow = flow.clone();
    flow.graph.nodes = vec![node.clone()];
    flow.graph.wires.clear();
    flow
}

fn field_title(field: &str) -> String {
    match field {
        "name" => "Its name".into(),
        "summary" => "Its description".into(),
        "limits" => "Its limits".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

fn wire_title(flow: &Flow, value: &Option<Json>) -> Option<String> {
    let wire: crate::model::Wire = serde_json::from_value(value.clone()?).ok()?;
    let name = |id| flow.graph.node(id).map_or_else(|| id.to_string(), node_title);
    let (from, to) = (name(&wire.from.node), name(&wire.to.node));
    Some(match wire.kind {
        crate::model::WireKind::CanTalk => format!("{from} can ask {to}"),
        crate::model::WireKind::Results => format!("{to} gets {from}'s {}", wire.from.port),
        crate::model::WireKind::HandsWorkTo => format!("{from} hands work to {to}"),
        crate::model::WireKind::RunsNext => format!("{to} runs after {from}"),
    })
}

/// "up to 5×", "at most 3×": what differs on a wire both changed.
fn wire_words(_: &Flow, value: &Json) -> String {
    let ask = value.get("ask").and_then(|ask| ask.get("max")).and_then(Json::as_u64);
    let retry = value.get("retry").and_then(Json::as_u64);
    match (ask, retry) {
        (Some(max), _) => format!("up to {max}×"),
        (None, Some(times)) => format!("at most {times}×"),
        _ => {
            let mut object: Map<String, Json> = value.as_object().cloned().unwrap_or_default();
            object.remove("id");
            Json::Object(object).to_string()
        }
    }
}

/// The three versions git keeps of a conflicted file (`:1:`, `:2:`, `:3:`
/// of `git show`; no `:1:` when both sides added the file), parsed; `None`
/// when one doesn't read as a flow.
pub fn parse_stages(base: Option<&str>, yours: &str, theirs: &str) -> Option<(Option<Flow>, Flow, Flow)> {
    let base = match base {
        Some(base) => Some(crate::parse(base).ok()?),
        None => None,
    };
    Some((base, crate::parse(yours).ok()?, crate::parse(theirs).ok()?))
}

/// Whether a flow file's text has git's conflict markers in it.
pub fn has_conflict_markers(text: &str) -> bool {
    text.lines().any(|line| line.starts_with("<<<<<<< ")) && text.lines().any(|line| line.starts_with(">>>>>>> "))
}

#[cfg(test)]
mod tests;
