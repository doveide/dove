//! The flow being edited: the [`Flow`], which level of it is shown (the
//! swarms entered), the selection, the undo history of [`Edit`]s, the
//! problems validation finds, and saving through the [`FlowStore`] 400 ms
//! after the last change ("your flow · saved").

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_flow::{
    Problem, Severity, Target,
    model::{Flow, Graph, Node, NodeId, NodeKind, SwarmId, Wire, WireId},
    store::FlowStore,
};
use gpui_kit::component::history::UndoHistory;
use gpui_kit::*;

use super::edit::{self, Edit, FlowMeta, Fragment, Ids, ScopePath};
use super::geometry;

/// Saving waits this long after the last change.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
/// Typing into one field within this long of the last keystroke is one undo step.
const TYPING_GROUP: Duration = Duration::from_millis(1200);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub nodes: BTreeSet<NodeId>,
    pub wires: BTreeSet<WireId>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.wires.is_empty()
    }

    pub fn node(id: NodeId) -> Self {
        Selection { nodes: BTreeSet::from([id]), wires: BTreeSet::new() }
    }

    pub fn wire(id: WireId) -> Self {
        Selection { nodes: BTreeSet::new(), wires: BTreeSet::from([id]) }
    }

    /// The one node selected, when exactly one thing is.
    pub fn single_node(&self) -> Option<&NodeId> {
        (self.nodes.len() == 1 && self.wires.is_empty()).then(|| self.nodes.iter().next()).flatten()
    }

    pub fn single_wire(&self) -> Option<&WireId> {
        (self.wires.len() == 1 && self.nodes.is_empty()).then(|| self.wires.iter().next()).flatten()
    }
}

/// The title bar's "your flow · saved".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveState {
    Saved,
    /// Changed; saving after the debounce.
    Pending,
    Saving,
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum DocEvent {
    /// The flow changed (an edit, undo or redo).
    Changed,
    SelectionChanged,
    /// A swarm was entered or left.
    ScopeChanged,
    /// What the title bar's saved state says changed.
    Saved,
}

/// A run of typing into one field, so it undoes as one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldKey {
    pub scope: ScopePath,
    pub node: Option<NodeId>,
    pub field: &'static str,
}

pub struct FlowDoc {
    flow: Flow,
    scope: ScopePath,
    selection: Selection,
    history: UndoHistory<Edit>,
    /// The field being typed into and when, for grouping.
    typing: Option<(FieldKey, Instant)>,
    ids: Ids,
    /// Structural problems, recomputed on every change.
    problems: Vec<Problem>,
    /// The environment's (models signed in, MCP servers set up), merged in.
    env_problems: Vec<Problem>,
    store: Option<Arc<FlowStore>>,
    /// The rev the last save wrote.
    saved_rev: u32,
    save: SaveState,
    save_task: Option<Task<()>>,
    /// Bumped on every change, so a slow save doesn't mark newer edits saved.
    version: u64,
}

impl EventEmitter<DocEvent> for FlowDoc {}

impl FlowDoc {
    /// `store`: where it saves (`None`: a scratch flow that isn't saved, as
    /// the tests use).
    pub fn new(flow: Flow, store: Option<Arc<FlowStore>>) -> Self {
        let ids = Ids::for_flow(&flow);
        let saved_rev = flow.rev;
        let mut doc = FlowDoc {
            flow,
            scope: Vec::new(),
            selection: Selection::default(),
            history: UndoHistory::new(),
            typing: None,
            ids,
            problems: Vec::new(),
            env_problems: Vec::new(),
            store,
            saved_rev,
            save: SaveState::Saved,
            save_task: None,
            version: 0,
        };
        doc.revalidate();
        doc
    }

    pub fn flow(&self) -> &Flow {
        &self.flow
    }

    pub fn scope(&self) -> &[NodeId] {
        &self.scope
    }

    /// The graph shown: the top level or the swarm entered.
    pub fn graph(&self) -> &Graph {
        edit::graph(&self.flow, &self.scope).unwrap_or(&self.flow.graph)
    }

    /// The swarm entered, if any.
    pub fn scope_swarm(&self) -> Option<SwarmId> {
        edit::scope_swarm(&self.flow, &self.scope)
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn save_state(&self) -> &SaveState {
        &self.save
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn ids(&mut self) -> &mut Ids {
        &mut self.ids
    }

    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.graph().node(id)
    }

    pub fn wire(&self, id: &WireId) -> Option<&Wire> {
        self.graph().wire(id)
    }

    // Problems.

    /// Every problem, errors first: structural ones and the environment's.
    pub fn problems(&self) -> impl Iterator<Item = &Problem> {
        let errors = self.problems.iter().chain(&self.env_problems).filter(|problem| problem.severity == Severity::Error);
        let warnings = self.problems.iter().chain(&self.env_problems).filter(|problem| problem.severity == Severity::Warning);
        errors.chain(warnings)
    }

    pub fn error_count(&self) -> usize {
        self.problems().filter(|problem| problem.severity == Severity::Error).count()
    }

    pub fn warning_count(&self) -> usize {
        self.problems().filter(|problem| problem.severity == Severity::Warning).count()
    }

    /// The problems that point at `node` in the shown graph.
    pub fn node_problems(&self, node: &NodeId) -> Vec<&Problem> {
        let scope = self.scope_swarm();
        self.problems()
            .filter(|problem| {
                problem.at.iter().any(|target| matches!(target, Target::Node { scope: at, node: id } if *at == scope && id == node))
            })
            .collect()
    }

    pub fn wire_problems(&self, wire: &WireId) -> Vec<&Problem> {
        let scope = self.scope_swarm();
        self.problems()
            .filter(|problem| {
                problem.at.iter().any(|target| matches!(target, Target::Wire { scope: at, wire: id } if *at == scope && id == wire))
            })
            .collect()
    }

    /// Agent nodes anywhere in the flow, swarms' included (the pill's "6 agents").
    pub fn agent_count(&self) -> usize {
        std::iter::once(&self.flow.graph)
            .chain(self.flow.swarms.values().map(|swarm| &swarm.graph))
            .flat_map(|graph| &graph.nodes)
            .filter(|node| node.kind.agent().is_some())
            .count()
    }

    pub fn set_env_problems(&mut self, problems: Vec<Problem>, cx: &mut Context<Self>) {
        self.env_problems = problems;
        cx.emit(DocEvent::Changed);
        cx.notify();
    }

    fn revalidate(&mut self) {
        self.problems = dove_flow::validate(&self.flow);
    }

    // Changes.

    /// Apply `edit` as one undo step.
    pub fn apply(&mut self, edit: Edit, cx: &mut Context<Self>) {
        self.typing = None;
        edit.apply(&mut self.flow);
        self.history.push(edit);
        self.changed(cx);
    }

    /// Apply a field's edit; typing into the same field within a moment
    /// joins the previous step.
    pub fn apply_typing(&mut self, key: FieldKey, edit: Edit, cx: &mut Context<Self>) {
        let joins = self
            .typing
            .as_ref()
            .is_some_and(|(last, at)| *last == key && at.elapsed() <= TYPING_GROUP && self.history.can_undo());
        edit.apply(&mut self.flow);
        if joins {
            self.history.start_grouping();
            self.history.push(edit);
            self.history.end_grouping();
        } else {
            self.history.push(edit);
        }
        self.typing = Some((key, Instant::now()));
        self.changed(cx);
    }

    /// Change a node's fields in the shown graph (the inspector). `typing`
    /// groups keystrokes into one undo step.
    pub fn update_node(
        &mut self,
        node: &NodeId,
        typing: Option<&'static str>,
        change: impl FnOnce(&mut NodeKind),
        cx: &mut Context<Self>,
    ) {
        let Some(before) = self.node(node).map(|node| node.kind.clone()) else { return };
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        let edit = Edit::SetNode { scope: self.scope.clone(), node: node.clone(), before, after };
        match typing {
            Some(field) => {
                let key = FieldKey { scope: self.scope.clone(), node: Some(node.clone()), field };
                self.apply_typing(key, edit, cx);
            }
            None => self.apply(edit, cx),
        }
    }

    /// Change the flow's settings (name, limits, messaging).
    pub fn update_meta(&mut self, typing: Option<&'static str>, change: impl FnOnce(&mut FlowMeta), cx: &mut Context<Self>) {
        let before = FlowMeta::of(&self.flow);
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        let edit = Edit::SetFlow { before, after };
        match typing {
            Some(field) => self.apply_typing(FieldKey { scope: Vec::new(), node: None, field }, edit, cx),
            None => self.apply(edit, cx),
        }
    }

    /// Rename the swarm entered or placed by a Swarm node.
    pub fn rename_swarm(&mut self, swarm: &SwarmId, name: String, cx: &mut Context<Self>) {
        let Some(before) = self.flow.swarms.get(swarm).cloned() else { return };
        if before.name == name {
            return;
        }
        let after = dove_flow::model::Swarm { name, ..before.clone() };
        let edit = Edit::PutSwarm { id: swarm.clone(), before: Some(before), after: Some(after) };
        self.apply_typing(FieldKey { scope: Vec::new(), node: None, field: "swarm-name" }, edit, cx);
    }

    /// Positions moved live during a drag, not yet in the history.
    pub fn preview_moves(&mut self, moves: &[(NodeId, geometry::Pos)], cx: &mut Context<Self>) {
        let Some(graph) = edit::graph_mut(&mut self.flow, &self.scope) else { return };
        for (id, at) in moves {
            if let Some(node) = graph.nodes.iter_mut().find(|node| &node.id == id) {
                node.at = *at;
            }
        }
        cx.notify();
    }

    /// The drag ended: one undo step from where the nodes started.
    pub fn commit_moves(&mut self, moves: Vec<(NodeId, geometry::Pos, geometry::Pos)>, cx: &mut Context<Self>) {
        let moves: Vec<_> = moves.into_iter().filter(|(_, from, to)| from != to).collect();
        if moves.is_empty() {
            return;
        }
        let edit = Edit::Move { scope: self.scope.clone(), moves };
        // Already where the edit puts them.
        self.typing = None;
        self.history.push(edit);
        self.changed(cx);
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(changes) = self.history.undo() else { return };
        self.typing = None;
        for change in changes {
            change.inverse().apply(&mut self.flow);
        }
        self.after_history(cx);
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(changes) = self.history.redo() else { return };
        self.typing = None;
        for change in changes {
            change.apply(&mut self.flow);
        }
        self.after_history(cx);
    }

    fn after_history(&mut self, cx: &mut Context<Self>) {
        // A scope whose swarm went away goes up to where it still exists.
        while !self.scope.is_empty() && edit::graph(&self.flow, &self.scope).is_none() {
            self.scope.pop();
            cx.emit(DocEvent::ScopeChanged);
        }
        self.ids.see(&self.flow);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.version += 1;
        self.revalidate();
        self.prune_selection(cx);
        self.schedule_save(cx);
        cx.emit(DocEvent::Changed);
        cx.notify();
    }

    fn prune_selection(&mut self, cx: &mut Context<Self>) {
        let graph = edit::graph(&self.flow, &self.scope).unwrap_or(&self.flow.graph);
        let before = self.selection.clone();
        self.selection.nodes.retain(|id| graph.node(id).is_some());
        self.selection.wires.retain(|id| graph.wire(id).is_some());
        if self.selection != before {
            cx.emit(DocEvent::SelectionChanged);
        }
    }

    // Selection and scope.

    pub fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if self.selection == selection {
            return;
        }
        self.selection = selection;
        self.typing = None;
        cx.emit(DocEvent::SelectionChanged);
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let nodes = self.graph().nodes.iter().map(|node| node.id.clone()).collect();
        self.select(Selection { nodes, wires: BTreeSet::new() }, cx);
    }

    /// Show the swarm `node` places (double-click, Enter).
    pub fn enter(&mut self, node: &NodeId, cx: &mut Context<Self>) -> bool {
        let Some(NodeKind::Swarm { .. }) = self.node(node).map(|node| &node.kind) else { return false };
        let mut scope = self.scope.clone();
        scope.push(node.clone());
        if edit::graph(&self.flow, &scope).is_none() {
            return false;
        }
        self.scope = scope;
        self.selection = Selection::default();
        self.typing = None;
        cx.emit(DocEvent::ScopeChanged);
        cx.emit(DocEvent::SelectionChanged);
        cx.notify();
        true
    }

    /// Up a level (Esc, the crumb), selecting the swarm left.
    pub fn leave(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(left) = self.scope.pop() else { return false };
        self.selection = Selection::node(left);
        self.typing = None;
        cx.emit(DocEvent::ScopeChanged);
        cx.emit(DocEvent::SelectionChanged);
        cx.notify();
        true
    }

    /// Go to `depth` levels deep (0: the top), from a crumb.
    pub fn leave_to(&mut self, depth: usize, cx: &mut Context<Self>) {
        while self.scope.len() > depth {
            self.leave(cx);
        }
    }

    /// The crumbs past the flow's name: each entered swarm's name.
    pub fn scope_names(&self) -> Vec<String> {
        (1..=self.scope.len())
            .map(|depth| {
                edit::scope_swarm(&self.flow, &self.scope[..depth])
                    .and_then(|swarm| self.flow.swarms.get(&swarm).map(|swarm| swarm.name.clone()))
                    .unwrap_or_else(|| "Swarm".to_owned())
            })
            .collect()
    }

    /// Show the node or wire a problem points at: enter its swarm and select it.
    pub fn reveal(&mut self, target: &Target, cx: &mut Context<Self>) -> bool {
        let (scope, selection) = match target {
            Target::Node { scope, node } => (scope, Selection::node(node.clone())),
            Target::Wire { scope, wire } => (scope, Selection::wire(wire.clone())),
            Target::Flow => {
                self.select(Selection::default(), cx);
                return true;
            }
        };
        let path = match scope {
            None => Some(Vec::new()),
            Some(swarm) => scope_path_to(&self.flow, swarm),
        };
        let Some(path) = path else { return false };
        if path != self.scope {
            self.scope = path;
            cx.emit(DocEvent::ScopeChanged);
        }
        self.select(selection, cx);
        true
    }

    // Graph edits.

    pub fn delete_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = Edit::remove(&self.flow, &self.scope, &self.selection.nodes, &self.selection.wires) {
            self.apply(edit, cx);
        }
    }

    pub fn copy(&self) -> Option<String> {
        Fragment::copy(&self.flow, &self.scope, &self.selection.nodes).map(|fragment| fragment.to_json())
    }

    /// Paste clipboard text at `at` (world); selects what came in.
    pub fn paste(&mut self, text: &str, at: geometry::Pos, cx: &mut Context<Self>) -> bool {
        let Some(fragment) = Fragment::parse(text) else { return false };
        let (edit, pasted) = fragment.paste(&self.flow, &self.scope, at, &mut self.ids);
        self.apply(edit, cx);
        self.select(Selection { nodes: pasted, wires: BTreeSet::new() }, cx);
        true
    }

    pub fn duplicate(&mut self, cx: &mut Context<Self>) {
        let Some(fragment) = Fragment::copy(&self.flow, &self.scope, &self.selection.nodes) else { return };
        let min = fragment.nodes.iter().fold([f32::INFINITY, f32::INFINITY], |min, node| {
            [min[0].min(node.at[0]), min[1].min(node.at[1])]
        });
        let (edit, pasted) = fragment.paste(&self.flow, &self.scope, [min[0] + 32., min[1] + 32.], &mut self.ids);
        self.apply(edit, cx);
        self.select(Selection { nodes: pasted, wires: BTreeSet::new() }, cx);
    }

    /// Add `node` (its id is replaced by a fresh one) and `wires` to it
    /// (`None` ends are the new node), selecting it.
    pub fn add_node(&mut self, kind: NodeKind, at: geometry::Pos, wires: Vec<Wire>, cx: &mut Context<Self>) -> NodeId {
        let id = self.ids.node();
        let node = Node { id: id.clone(), at, kind };
        let wires = wires
            .into_iter()
            .map(|mut wire| {
                wire.id = self.ids.wire();
                if wire.from.node.as_str().is_empty() {
                    wire.from.node = id.clone();
                }
                if wire.to.node.as_str().is_empty() {
                    wire.to.node = id.clone();
                }
                wire
            })
            .collect();
        let edit = Edit::add(&self.flow, &self.scope, vec![node], wires);
        self.apply(edit, cx);
        self.select(Selection::node(id.clone()), cx);
        id
    }

    /// A new wire (its id is made here), as one undo step; `replacing` a
    /// wire it lifts off (dragging from a wired input).
    pub fn connect(&mut self, mut wire: Wire, replacing: Option<WireId>, cx: &mut Context<Self>) {
        wire.id = self.ids.wire();
        let mut edits = Vec::new();
        let mut scratch = self.flow.clone();
        if let Some(old) = replacing
            && let Some(remove) = Edit::remove(&self.flow, &self.scope, &BTreeSet::new(), &BTreeSet::from([old]))
        {
            remove.apply(&mut scratch);
            edits.push(remove);
        }
        edits.push(Edit::add(&scratch, &self.scope, Vec::new(), vec![wire]));
        self.apply(if edits.len() == 1 { edits.remove(0) } else { Edit::Batch(edits) }, cx);
    }

    /// Set a wire's retry count (`None`: not a retry).
    pub fn set_retry(&mut self, wire: &WireId, retry: Option<u8>, cx: &mut Context<Self>) {
        let Some(before) = self.wire(wire).cloned() else { return };
        if before.retry == retry {
            return;
        }
        let after = Wire { retry, ..before.clone() };
        self.apply(Edit::SetWire { scope: self.scope.clone(), before, after }, cx);
    }

    /// Ctrl+G. `Err` says why the selection can't become one.
    pub fn make_swarm(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let nodes = self.selection.nodes.clone();
        let (edit, node) = edit::make_swarm(&self.flow, &self.scope, &nodes, &mut self.ids, geometry::card_size)
            .map_err(|refusal| refusal.0)?;
        self.apply(edit, cx);
        self.select(Selection::node(node), cx);
        Ok(())
    }

    /// Ctrl+Shift+G on a selected Swarm node.
    pub fn ungroup(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(node) = self.selection.single_node().cloned() else {
            return Err("Select one swarm to ungroup.".to_owned());
        };
        let Some((edit, inner)) = edit::ungroup(&self.flow, &self.scope, &node, &mut self.ids, geometry::card_size) else {
            return Err("Only a swarm can be ungrouped.".to_owned());
        };
        self.apply(edit, cx);
        self.select(Selection { nodes: inner, wires: BTreeSet::new() }, cx);
        Ok(())
    }

    /// Replace the whole graph with `template`'s, keeping this flow's id,
    /// name and rev (Templates in the title bar), as one undo step.
    pub fn use_template(&mut self, template: Flow, cx: &mut Context<Self>) {
        let after = Flow {
            id: self.flow.id.clone(),
            name: self.flow.name.clone(),
            rev: self.flow.rev,
            ..template
        };
        let edit = Edit::Replace { before: Box::new(self.flow.clone()), after: Box::new(after) };
        self.scope.clear();
        cx.emit(DocEvent::ScopeChanged);
        self.apply(edit, cx);
        self.ids.see(&self.flow);
    }

    // Saving.

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else { return };
        self.save = SaveState::Pending;
        cx.emit(DocEvent::Saved);
        let version = self.version;
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let Some(mut flow) = this
                .update(cx, |this, cx| {
                    this.save = SaveState::Saving;
                    cx.emit(DocEvent::Saved);
                    let mut flow = this.flow.clone();
                    flow.rev = this.saved_rev;
                    flow
                })
                .ok()
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = store.save(&mut flow);
                    result.map(|()| flow.rev)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(rev) => {
                        this.saved_rev = rev;
                        this.flow.rev = rev;
                        if this.version == version {
                            this.save = SaveState::Saved;
                        }
                    }
                    Err(err) => this.save = SaveState::Failed(err.to_string()),
                }
                this.save_task = None;
                cx.emit(DocEvent::Saved);
                cx.notify();
            });
        }));
    }

    /// Write now (Done), not waiting for the debounce.
    pub fn flush(&mut self) -> Option<std::io::Result<()>> {
        let store = self.store.clone()?;
        if self.save == SaveState::Saved {
            return None;
        }
        self.save_task = None;
        let mut flow = self.flow.clone();
        flow.rev = self.saved_rev;
        let result = store.save(&mut flow);
        if result.is_ok() {
            self.saved_rev = flow.rev;
            self.flow.rev = flow.rev;
            self.save = SaveState::Saved;
        }
        Some(result)
    }

    /// The file this flow saves to.
    pub fn path(&self) -> Option<PathBuf> {
        self.store.as_ref().and_then(|store| store.path(&self.flow.id))
    }
}

/// The scope path (Swarm node ids from the top) that shows `swarm`.
pub fn scope_path_to(flow: &Flow, swarm: &SwarmId) -> Option<ScopePath> {
    fn search(flow: &Flow, graph: &Graph, swarm: &SwarmId, path: &mut ScopePath, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        for node in &graph.nodes {
            if let NodeKind::Swarm { swarm: placed } = &node.kind {
                path.push(node.id.clone());
                if placed == swarm {
                    return true;
                }
                if let Some(inner) = flow.swarms.get(placed)
                    && search(flow, &inner.graph, swarm, path, depth + 1)
                {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let mut path = Vec::new();
    search(flow, &flow.graph, swarm, &mut path, 0).then_some(path)
}
