//! The flow being edited: the [`Flow`], which level of it is shown (the
//! teams entered), the selection, the undo history of [`Edit`]s, the
//! problems validation finds, what Build with AI changed and you haven't
//! kept yet, and saving to where the flow lives (your flows, or the
//! project's `.dove/flows/`) 400 ms after the last change.

use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_flow::{
    Problem, Severity, Target,
    ai_session::{apply_make_safe, compute_highlights, scope_survives},
    model::{Comment, Flow, Graph, Node, NodeId, NodeKind, SwarmId, Wire, WireId},
    ops::FlowOp,
    store::FlowStore,
    verify::{ProofReport, VerifyPolicy, Violation, repair_ops, verify_flow},
};
use gpui_kit::component::history::UndoHistory;
use gpui_kit::*;

use super::edit::{self, Edit, FlowMeta, Fragment, Ids, ScopePath};
use super::geometry;

/// Where a flow is saved.
#[derive(Clone)]
pub enum Place {
    /// Your flows (the agent directory's store).
    User(Arc<FlowStore>),
    /// A project's flow file (`.dove/flows/<slug>.json`).
    Project(PathBuf),
}

/// What Build with AI changed and you haven't kept yet: drawn dashed
/// purple, not saved until Keep; Undo puts `before` back.
#[derive(Clone, Debug)]
pub struct AiChange {
    pub before: Flow,
    pub nodes: BTreeSet<(Option<SwarmId>, NodeId)>,
    pub wires: BTreeSet<(Option<SwarmId>, WireId)>,
}

impl AiChange {
    pub fn contains_node(&self, scope: Option<&SwarmId>, id: &NodeId) -> bool {
        self.nodes.contains(&(scope.cloned(), id.clone()))
    }

    pub fn contains_wire(&self, scope: Option<&SwarmId>, id: &WireId) -> bool {
        self.wires.contains(&(scope.cloned(), id.clone()))
    }
}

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
    /// The flow's file changed outside the editor.
    Outside(Outside),
}

/// What the editor did when the flow's file changed outside it (a Restore,
/// a pull, a run's "Save to the flow").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outside {
    /// Nothing was unsaved: it shows the file's flow.
    Reloaded,
    /// Your unsaved edits went on top of the file's change.
    Merged,
    /// Both changed the same things (or the file is gone or doesn't read):
    /// saving stopped so your edits don't overwrite it.
    Stuck,
}

/// Why saving stopped after [`Outside::Stuck`].
const STALE: &str = "the flow changed on disk too. Reopen it to see that version";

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
    /// Formal static verification certificate (V01–V04), recomputed on every change.
    proof: ProofReport,
    /// Deterministic $0 repair operations for current safety violations, cached on revalidate.
    cached_repairs: Vec<FlowOp>,
    /// The environment's (models signed in, MCP servers set up), merged in.
    env_problems: Vec<Problem>,
    place: Option<Place>,
    /// Build with AI's change, until Keep or Undo.
    ai: Option<AiChange>,
    /// Build with AI's change undone (Ctrl+Z or its Undo): back when Redo
    /// brings its flow back.
    shelved_ai: Option<AiChange>,
    /// The rev the last save wrote.
    saved_rev: u32,
    save: SaveState,
    save_task: Option<Task<()>>,
    /// Bumped on every change, so a slow save doesn't mark newer edits saved.
    version: u64,
    /// The file's text as last read or written (`None`: no file yet), to
    /// notice when something else changes it.
    disk: Option<String>,
    /// Bumped whenever `disk` changes, so a read started before a save isn't
    /// taken for a change made outside.
    disk_gen: u64,
    /// The file changed outside under unsaved edits that clash with it:
    /// nothing is saved until the flow is reopened.
    stale: bool,
}

impl EventEmitter<DocEvent> for FlowDoc {}

impl FlowDoc {
    /// `place`: where it saves (`None`: not saved yet, until Save flow).
    pub fn new(flow: Flow, place: Option<Place>) -> Self {
        let ids = Ids::for_flow(&flow);
        let saved_rev = flow.rev;
        let disk = place.as_ref().and_then(|place| file_of(place, &flow.id)).and_then(|file| std::fs::read_to_string(file).ok());
        let mut doc = FlowDoc {
            flow,
            scope: Vec::new(),
            selection: Selection::default(),
            history: UndoHistory::new(),
            typing: None,
            ids,
            problems: Vec::new(),
            proof: ProofReport { violations: Vec::new(), tainted_nodes: Default::default(), dominators: Default::default() },
            cached_repairs: Vec::new(),
            env_problems: Vec::new(),
            place,
            ai: None,
            shelved_ai: None,
            saved_rev,
            save: SaveState::Saved,
            save_task: None,
            version: 0,
            disk,
            disk_gen: 0,
            stale: false,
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

    /// Whether the flow has edits not yet written to disk (unsaved flow,
    /// pending/in-flight/failed save, or unkept Build with AI changes).
    pub fn is_dirty(&self) -> bool {
        self.place.is_none() || self.ai.is_some() || !matches!(self.save, SaveState::Saved)
    }

    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.graph().node(id)
    }

    pub fn wire(&self, id: &WireId) -> Option<&Wire> {
        self.graph().wire(id)
    }

    // Problems.

    /// Every problem, errors first: structural ones and the environment's.
    /// A node turned off is skipped in runs: what's wrong with it alone
    /// waits until it's on (its card says why it's off).
    pub fn problems(&self) -> impl Iterator<Item = &Problem> {
        let all = move || self.problems.iter().chain(&self.env_problems).filter(move |problem| !self.only_off(problem));
        let errors = all().filter(|problem| problem.severity == Severity::Error);
        let warnings = all().filter(|problem| problem.severity == Severity::Warning);
        errors.chain(warnings)
    }

    /// Whether everything `problem` points at is a node turned off.
    fn only_off(&self, problem: &Problem) -> bool {
        !problem.at.is_empty()
            && problem.at.iter().all(|target| match target {
                Target::Node { scope, node } => {
                    let graph = match scope {
                        None => Some(&self.flow.graph),
                        Some(swarm) => self.flow.swarms.get(swarm).map(|swarm| &swarm.graph),
                    };
                    graph.and_then(|graph| graph.node(node)).is_some_and(|node| node.off)
                }
                _ => false,
            })
    }

    pub fn error_count(&self) -> usize {
        self.problems().filter(|problem| problem.severity == Severity::Error).count()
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

    pub fn set_env_problems(&mut self, problems: Vec<Problem>, cx: &mut Context<Self>) {
        self.env_problems = problems;
        cx.emit(DocEvent::Changed);
        cx.notify();
    }

    fn revalidate(&mut self) {
        self.problems = dove_flow::validate(&self.flow);
        self.proof = verify_flow(&self.flow, VerifyPolicy::default());
        self.cached_repairs = if self.proof.is_safe() { Vec::new() } else { repair_ops(&self.flow, &self.proof) };
        self.problems.extend(verification_problems(&self.flow, &self.proof));
    }

    /// Formal safety proof certificate (V01–V04) for the current flow.
    pub fn proof(&self) -> &ProofReport {
        &self.proof
    }

    /// Cached deterministic `$0` repair operations for the current flow.
    pub fn cached_repairs(&self) -> &[FlowOp] {
        &self.cached_repairs
    }

    /// Whether the flow has V01–V04 safety warnings that can be fixed deterministically at $0.
    pub fn can_make_safe(&self) -> bool {
        !self.proof.is_safe() && !self.cached_repairs.is_empty()
    }

    /// Apply deterministic `$0` V01–V04 safety repairs as one undoable step.
    pub fn make_safe(&mut self, cx: &mut Context<Self>) -> Result<String, String> {
        let repairs = self.cached_repairs.clone();
        if repairs.is_empty() {
            return Err("No automatic safety repair is available for this flow.".to_owned());
        }
        let mut repaired = apply_make_safe(&self.flow, &repairs)?;
        repaired.flow.id = self.flow.id.clone();
        repaired.flow.rev = self.flow.rev;
        if same_flow(&self.flow, &repaired.flow) {
            return Err("No automatic safety repair changed this flow.".to_owned());
        }
        let edit = Edit::Replace { before: Box::new(self.flow.clone()), after: Box::new(repaired.flow.clone()) };
        if !self.scope.is_empty() && !scope_survives(&repaired.flow, &self.scope) {
            self.scope.clear();
            cx.emit(DocEvent::ScopeChanged);
        }
        self.apply(edit, cx);
        Ok(repaired.note)
    }

    // Changes.

    /// Apply `edit` as one undo step.
    pub fn apply(&mut self, edit: Edit, cx: &mut Context<Self>) {
        self.typing = None;
        self.shelved_ai = None;
        edit.apply(&mut self.flow);
        self.history.push(edit);
        self.changed(cx);
    }

    /// Apply a field's edit; typing into the same field within a moment
    /// joins the previous step.
    pub fn apply_typing(&mut self, key: FieldKey, edit: Edit, cx: &mut Context<Self>) {
        let joins = self.typing.as_ref().is_some_and(|(last, at)| *last == key && at.elapsed() <= TYPING_GROUP && self.history.can_undo());
        edit.apply(&mut self.flow);
        if joins {
            self.history.start_grouping();
            self.history.push(edit);
            self.history.end_grouping();
        } else {
            self.history.push(edit);
        }
        self.typing = Some((key, Instant::now()));
        self.shelved_ai = None;
        self.changed(cx);
    }

    /// Change a node's fields in the shown graph (the inspector). `typing`
    /// groups keystrokes into one undo step.
    pub fn update_node(&mut self, node: &NodeId, typing: Option<&'static str>, change: impl FnOnce(&mut NodeKind), cx: &mut Context<Self>) {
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
        self.shelved_ai = None;
        self.history.push(edit);
        self.changed(cx);
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(changes) = self.history.undo() else { return };
        self.typing = None;
        let replaced = changes.iter().any(|change| matches!(change, Edit::Replace { .. }));
        for change in changes {
            change.inverse().apply(&mut self.flow);
        }
        if replaced {
            self.track_ai();
        }
        self.after_history(cx);
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        let Some(changes) = self.history.redo() else { return };
        self.typing = None;
        let replaced = changes.iter().any(|change| matches!(change, Edit::Replace { .. }));
        for change in changes {
            change.apply(&mut self.flow);
        }
        if replaced {
            self.track_ai();
        }
        self.after_history(cx);
    }

    /// Undo or Redo went past Build with AI's change: undone, it's set aside
    /// (nothing to keep, saving goes on); redone, it waits for Keep again.
    fn track_ai(&mut self) {
        if self.ai.as_ref().is_some_and(|ai| same_flow(&ai.before, &self.flow)) {
            self.shelved_ai = self.ai.take();
        } else if self.ai.is_none() && self.shelved_ai.as_ref().is_some_and(|ai| !same_flow(&ai.before, &self.flow)) {
            self.ai = self.shelved_ai.take();
        }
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
        self.ids.see(&self.flow);
        if let Some(ai) = &mut self.ai {
            let hl = compute_highlights(&ai.before, &self.flow);
            ai.nodes = hl.all_nodes();
            ai.wires = hl.all_wires();
        }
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
                    .unwrap_or_else(|| "Team".to_owned())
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
        let min = fragment.nodes.iter().fold([f32::INFINITY, f32::INFINITY], |min, node| [min[0].min(node.at[0]), min[1].min(node.at[1])]);
        let (edit, pasted) = fragment.paste(&self.flow, &self.scope, [min[0] + 32., min[1] + 32.], &mut self.ids);
        self.apply(edit, cx);
        self.select(Selection { nodes: pasted, wires: BTreeSet::new() }, cx);
    }

    /// "Add a member" in the team shown: a new agent (`kind`, or a blank
    /// "Member") in the members' row that the Lead can ask (141904), else
    /// right of the team's cards.
    pub fn add_member(&mut self, kind: Option<NodeKind>, cx: &mut Context<Self>) -> NodeId {
        let rect = |node: &Node| {
            let [w, h] = geometry::card_size(&self.flow, node);
            geometry::Rect { x: node.at[0], y: node.at[1], w, h }
        };
        let graph = self.graph();
        let lead = graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::TeamLead(_))).map(|node| node.id.clone());
        let at = match geometry::member_slot(graph, rect) {
            Some(slot) => [slot.x, slot.y],
            None => {
                let right = graph.nodes.iter().map(|node| rect(node).right()).fold(0f32, f32::max);
                let bottom = graph.nodes.iter().map(|node| node.at[1]).fold(0f32, f32::max);
                [right - 220., bottom]
            }
        };
        let kind = kind.unwrap_or_else(|| {
            NodeKind::Agent(dove_flow::model::AgentNode {
                role: "Member".to_owned(),
                returns: Some(dove_flow::model::Returns { ty: dove_flow::model::PinType::Text, name: "answer".to_owned() }),
                ..Default::default()
            })
        });
        let asked = lead.map(|lead| {
            let mut wire = Wire::new(
                WireId::new(""),
                dove_flow::model::WireKind::HandsWorkTo,
                dove_flow::model::PortRef { node: lead, port: dove_flow::model::PortId::new("hands") },
                dove_flow::model::PortRef { node: NodeId::new(""), port: dove_flow::model::PortId::new("task") },
            );
            wire.ask = Some(Default::default());
            wire
        });
        self.add_node(kind, geometry::snap(at), asked.into_iter().collect(), cx)
    }

    /// Add `node` (its id is replaced by a fresh one) and `wires` to it
    /// (`None` ends are the new node), selecting it.
    pub fn add_node(&mut self, kind: NodeKind, at: geometry::Pos, wires: Vec<Wire>, cx: &mut Context<Self>) -> NodeId {
        // A team: a new one (a Lead in it), or a saved one ("saved:<name>").
        if let NodeKind::Swarm { swarm } = &kind {
            if swarm.as_str().is_empty() {
                let lead = NodeKind::Agent(dove_flow::model::AgentNode {
                    role: edit::free_role(&self.flow, "Lead"),
                    purpose: "Splits the job, asks members, writes the answer".to_owned(),
                    returns: Some(dove_flow::model::Returns { ty: dove_flow::model::PinType::Text, name: "answer".to_owned() }),
                    ..Default::default()
                });
                let id = self.add_node(lead, at, wires, cx);
                if let Err(why) = self.make_swarm(false, cx) {
                    log::warn!("a new team couldn't be made: {why}");
                }
                return self.selection.single_node().cloned().unwrap_or(id);
            }
            if let Some(name) = swarm.as_str().strip_prefix("saved:")
                && let Some(team) = super::teams::list().into_iter().find(|team| team.name == name)
            {
                return self.add_team(team, at, cx);
            }
        }
        let id = self.ids.node();
        let kind = edit::with_free_role(&self.flow, kind);
        let at = free_position(self.graph(), at);
        let node = Node { name: String::new(), color: None, off: false, id: id.clone(), at, kind };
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

    /// A new wire (its id is made here), as one undo step, `replacing` the
    /// wires it takes the place of (one lifted off a wired input, the one on
    /// a single input it's dropped on).
    pub fn connect(&mut self, mut wire: Wire, replacing: impl IntoIterator<Item = WireId>, cx: &mut Context<Self>) {
        wire.id = self.ids.wire();
        let mut edits = Vec::new();
        let mut scratch = self.flow.clone();
        let replacing: BTreeSet<WireId> = replacing.into_iter().collect();
        if !replacing.is_empty()
            && let Some(remove) = Edit::remove(&self.flow, &self.scope, &BTreeSet::new(), &replacing)
        {
            remove.apply(&mut scratch);
            edits.push(remove);
        }
        edits.push(Edit::add(&scratch, &self.scope, Vec::new(), vec![wire]));
        self.apply(if edits.len() == 1 { edits.remove(0) } else { Edit::Batch(edits) }, cx);
    }

    /// A saved team placed at `at`: a copy of its definition and its node,
    /// as one undo step.
    pub fn add_team(&mut self, team: dove_flow::model::Swarm, at: geometry::Pos, cx: &mut Context<Self>) -> NodeId {
        let swarm = edit::swarm_id(&self.flow, &team.name);
        let id = self.ids.node();
        let node =
            Node { name: String::new(), color: None, off: false, id: id.clone(), at, kind: NodeKind::Swarm { swarm: swarm.clone() } };
        let mut scratch = self.flow.clone();
        let put = Edit::PutSwarm { id: swarm, before: None, after: Some(team) };
        put.apply(&mut scratch);
        let add = Edit::add(&scratch, &self.scope, vec![node], Vec::new());
        self.apply(Edit::Batch(vec![put, add]), cx);
        self.ids.see(&self.flow);
        self.select(Selection::node(id.clone()), cx);
        id
    }

    /// Change the team `swarm`'s definition (Members get, Limits) as one step.
    pub fn put_swarm(&mut self, swarm: &SwarmId, change: impl FnOnce(&mut dove_flow::model::Swarm), cx: &mut Context<Self>) {
        let Some(before) = self.flow.swarms.get(swarm).cloned() else { return };
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        self.apply(Edit::PutSwarm { id: swarm.clone(), before: Some(before), after: Some(after) }, cx);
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

    /// Ctrl+G (`new_lead`: a new Lead asks the selected agents; a new team
    /// already is its Lead). `Err` says why the selection can't become one.
    pub fn make_swarm(&mut self, new_lead: bool, cx: &mut Context<Self>) -> Result<(), String> {
        let nodes = self.selection.nodes.clone();
        let (edit, node) =
            edit::make_swarm(&self.flow, &self.scope, &nodes, new_lead, &mut self.ids, geometry::card_size).map_err(|refusal| refusal.0)?;
        self.apply(edit, cx);
        self.select(Selection::node(node), cx);
        Ok(())
    }

    /// Ctrl+Shift+G on a selected Swarm node.
    pub fn ungroup(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(node) = self.selection.single_node().cloned() else {
            return Err("Select one team to ungroup.".to_owned());
        };
        let Some((edit, inner)) = edit::ungroup(&self.flow, &self.scope, &node, &mut self.ids, geometry::card_size) else {
            return Err("Only a team can be ungrouped.".to_owned());
        };
        self.apply(edit, cx);
        self.select(Selection { nodes: inner, wires: BTreeSet::new() }, cx);
        Ok(())
    }

    /// Auto-layout the shown graph using each card's real size, as one undo
    /// step. Returns `true` if any node or wire moved.
    pub fn tidy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = edit::tidy(&self.flow, &self.scope, geometry::card_size) else {
            return false;
        };
        self.apply(edit, cx);
        true
    }

    // Saving.

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Its file changed under clashing edits: nothing saves until reopened.
        if self.stale {
            return;
        }
        // Build with AI's change waits for Keep; an unsaved flow for Save flow.
        let Some(place) = self.place.clone().filter(|_| self.ai.is_none()) else {
            self.save = SaveState::Pending;
            cx.emit(DocEvent::Saved);
            return;
        };
        self.save = SaveState::Pending;
        cx.emit(DocEvent::Saved);
        let version = self.version;
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let Some((mut flow, seen)) = this
                .update(cx, |this, cx| {
                    this.save = SaveState::Saving;
                    cx.emit(DocEvent::Saved);
                    let mut flow = this.flow.clone();
                    flow.rev = this.saved_rev;
                    (flow, this.disk.clone())
                })
                .ok()
            else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { write_checked(&place, &mut flow, None, seen.as_deref()).map(|written| (flow.rev, written)) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.save_task = None;
                match result {
                    Ok((rev, Written::Saved(text))) => {
                        this.saved_rev = rev;
                        this.flow.rev = rev;
                        this.wrote(text);
                        if this.version == version {
                            this.save = SaveState::Saved;
                        }
                    }
                    Ok((_, Written::Changed(text))) => this.outside_changed(text, cx),
                    Err(err) => this.save = SaveState::Failed(err.to_string()),
                }
                cx.emit(DocEvent::Saved);
                cx.notify();
            });
        }));
    }

    /// Write now, not waiting for the debounce; `note` says why in the
    /// project's versions ("Built with AI, kept by you").
    pub fn flush_noted(&mut self, note: Option<&str>, cx: &mut Context<Self>) -> Option<std::io::Result<()>> {
        let place = self.place.clone()?;
        if self.stale || self.ai.is_some() || (self.save == SaveState::Saved && note.is_none()) {
            return None;
        }
        self.save_task = None;
        let mut flow = self.flow.clone();
        flow.rev = self.saved_rev;
        match write_checked(&place, &mut flow, note, self.disk.as_deref()) {
            Ok(Written::Saved(text)) => {
                self.saved_rev = flow.rev;
                self.flow.rev = flow.rev;
                self.save = SaveState::Saved;
                self.wrote(text);
                cx.emit(DocEvent::Saved);
                cx.notify();
                Some(Ok(()))
            }
            // Changed on disk: the edits go on top of that change and are
            // written then, or saving stops.
            Ok(Written::Changed(text)) => {
                self.outside_changed(text, cx);
                if self.stale { Some(Err(std::io::Error::other(STALE))) } else { self.flush_noted(note, cx) }
            }
            Err(err) => Some(Err(err)),
        }
    }

    /// Write now (leaving the editor), not waiting for the debounce.
    pub fn flush(&mut self, cx: &mut Context<Self>) -> Option<std::io::Result<()>> {
        self.flush_noted(None, cx)
    }

    /// Where it saves; `None` until Save flow.
    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    /// Save flow: from now on it saves at `place`, starting now.
    pub fn set_place(&mut self, place: Place, cx: &mut Context<Self>) -> std::io::Result<()> {
        self.place = Some(place);
        self.save = SaveState::Pending;
        self.wrote(None);
        let result = self.flush(cx).unwrap_or(Ok(()));
        cx.emit(DocEvent::Saved);
        cx.notify();
        result
    }

    /// The flow with its id replaced (a project file keeps its own).
    pub fn set_id(&mut self, id: dove_flow::model::FlowId) {
        self.flow.id = id;
    }

    /// A save wrote the file, which holds `text` now.
    fn wrote(&mut self, text: Option<String>) {
        self.disk = text;
        self.disk_gen += 1;
    }

    /// The file to watch for changes made outside the editor, and which
    /// read of it [`Self::disk_read`] compares against (`None`: nothing to
    /// watch).
    pub fn watch(&self) -> Option<(PathBuf, u64)> {
        if self.stale || self.disk.is_none() {
            return None;
        }
        Some((file_of(self.place.as_ref()?, &self.flow.id)?, self.disk_gen))
    }

    /// The watched file holds `text` now (`None`: it's gone), read when
    /// [`Self::watch`] gave `generation`.
    pub fn disk_read(&mut self, generation: u64, text: Option<String>, cx: &mut Context<Self>) {
        // A save since the read (or one under way) wrote it itself.
        if generation != self.disk_gen || self.save_task.is_some() || self.stale || text == self.disk {
            return;
        }
        self.outside_changed(text, cx);
    }

    /// The file changed outside the editor (a Restore, a pull, a run's
    /// "Save to the flow"): `text` is what it holds now (`None`: it's gone).
    /// With nothing unsaved the flow becomes the file's; unsaved edits (Build
    /// with AI's change too) go on top of the file's change when they don't
    /// touch the same things; else saving stops, so they don't overwrite it.
    fn outside_changed(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let theirs = text.as_deref().and_then(|text| dove_flow::parse(text).ok()).map(|flow| Flow { id: self.flow.id.clone(), ..flow });
        let base = self.disk.as_deref().and_then(|text| dove_flow::parse(text).ok());
        let unsaved = self.ai.is_some() || self.save != SaveState::Saved;
        let outcome = match theirs {
            Some(theirs) if !unsaved => {
                self.saved_rev = theirs.rev;
                self.save = SaveState::Saved;
                self.wrote(text);
                self.set_flow(theirs, cx);
                Outside::Reloaded
            }
            Some(theirs) => {
                let onto = |yours: &Flow| base.as_ref().and_then(|base| dove_flow::merge::onto(base, yours, &theirs));
                let before = self.ai.as_ref().map(|ai| onto(&ai.before));
                match (onto(&self.flow), before) {
                    (Some(merged), before @ (None | Some(Some(_)))) => {
                        if let (Some(ai), Some(Some(before))) = (&mut self.ai, before) {
                            ai.before = before;
                        }
                        self.saved_rev = theirs.rev;
                        self.wrote(text);
                        self.set_flow(Flow { rev: theirs.rev, ..merged }, cx);
                        self.schedule_save(cx);
                        Outside::Merged
                    }
                    _ => self.stop_saving(),
                }
            }
            None => self.stop_saving(),
        };
        cx.emit(DocEvent::Outside(outcome));
        cx.emit(DocEvent::Saved);
        cx.notify();
    }

    fn stop_saving(&mut self) -> Outside {
        self.stale = true;
        self.save_task = None;
        self.save = SaveState::Failed(STALE.to_owned());
        Outside::Stuck
    }

    /// The whole flow replaced by one from outside: no undo across it.
    fn set_flow(&mut self, flow: Flow, cx: &mut Context<Self>) {
        self.flow = flow;
        self.history.clear();
        self.typing = None;
        self.shelved_ai = None;
        while !self.scope.is_empty() && edit::graph(&self.flow, &self.scope).is_none() {
            self.scope.pop();
            cx.emit(DocEvent::ScopeChanged);
        }
        self.ids.see(&self.flow);
        self.version += 1;
        self.revalidate();
        self.prune_selection(cx);
        cx.emit(DocEvent::Changed);
    }

    // Build with AI.

    /// What Build with AI changed and you haven't kept yet.
    pub fn ai(&self) -> Option<&AiChange> {
        self.ai.as_ref()
    }

    /// Build with AI's `after`: shown at once as one undo step, marked as
    /// AI's (what it added or modified) and not saved until [`Self::keep_ai`].
    pub fn apply_ai(&mut self, after: Flow, cx: &mut Context<Self>) {
        let before = self.ai.as_ref().map_or_else(|| self.flow.clone(), |ai| ai.before.clone());
        let hl = compute_highlights(&before, &after);
        let change = AiChange { before, nodes: hl.all_nodes(), wires: hl.all_wires() };
        self.ai = Some(change);
        let edit = Edit::Replace { before: Box::new(self.flow.clone()), after: Box::new(after.clone()) };
        if !self.scope.is_empty() && !scope_survives(&after, &self.scope) {
            self.scope.clear();
            cx.emit(DocEvent::ScopeChanged);
        }
        self.apply(edit, cx);
        self.ids.see(&self.flow);
    }

    /// Keep: AI's change is yours now, and saved.
    pub fn keep_ai(&mut self, cx: &mut Context<Self>) -> Option<std::io::Result<()>> {
        self.ai.take()?;
        self.shelved_ai = None;
        let saved = self.flush_noted(Some("Built with AI, kept by you"), cx);
        cx.emit(DocEvent::Changed);
        cx.notify();
        saved
    }

    /// Undo: the flow as it was before Build with AI's change.
    pub fn undo_ai(&mut self, cx: &mut Context<Self>) {
        let Some(ai) = self.ai.take() else { return };
        let edit = Edit::Replace { before: Box::new(self.flow.clone()), after: Box::new(ai.before.clone()) };
        if !self.scope.is_empty() {
            self.scope.clear();
            cx.emit(DocEvent::ScopeChanged);
        }
        self.apply(edit, cx);
        self.ids.see(&self.flow);
        // Ctrl+Z brings it back to keep.
        self.shelved_ai = Some(ai);
    }

    // Nodes, wires and comments as wholes.

    /// Change a node's name, colour, turned off or kind (one undo step;
    /// `typing` groups keystrokes).
    pub fn update_whole(&mut self, node: &NodeId, typing: Option<&'static str>, change: impl FnOnce(&mut Node), cx: &mut Context<Self>) {
        let Some(before) = self.node(node).cloned() else { return };
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        let edit = Edit::PutNode { scope: self.scope.clone(), before, after };
        match typing {
            Some(field) => self.apply_typing(FieldKey { scope: self.scope.clone(), node: Some(node.clone()), field }, edit, cx),
            None => self.apply(edit, cx),
        }
    }

    /// Replace a wire of the shown graph with `after` (same id).
    pub fn put_wire(&mut self, after: Wire, cx: &mut Context<Self>) {
        let Some(before) = self.wire(&after.id).cloned() else { return };
        if before == after {
            return;
        }
        self.apply(Edit::SetWire { scope: self.scope.clone(), before, after }, cx);
    }

    /// A wire's reroute dots moved live during a drag, not yet in the history.
    pub fn preview_wire(&mut self, wire: &Wire, cx: &mut Context<Self>) {
        let Some(graph) = edit::graph_mut(&mut self.flow, &self.scope) else { return };
        if let Some(at) = graph.wires.iter_mut().find(|at| at.id == wire.id) {
            *at = wire.clone();
        }
        cx.notify();
    }

    /// A drag of a wire's dot ended: one undo step from `before`.
    pub fn commit_wire(&mut self, before: Wire, cx: &mut Context<Self>) {
        let Some(after) = self.wire(&before.id).cloned() else { return };
        if after == before {
            return;
        }
        self.typing = None;
        self.history.push(Edit::SetWire { scope: self.scope.clone(), before, after });
        self.changed(cx);
    }

    /// The shown graph's comments, replaced as one undo step.
    pub fn set_comments(&mut self, after: Vec<Comment>, typing: Option<&'static str>, cx: &mut Context<Self>) {
        let before = self.graph().comments.clone();
        if before == after {
            return;
        }
        let edit = Edit::SetComments { scope: self.scope.clone(), before, after };
        match typing {
            Some(field) => self.apply_typing(FieldKey { scope: self.scope.clone(), node: None, field }, edit, cx),
            None => self.apply(edit, cx),
        }
    }

    /// Comments moved or resized live during a drag (with the nodes they
    /// carry), not yet in the history.
    pub fn preview_comments(&mut self, comments: Vec<Comment>, cx: &mut Context<Self>) {
        if let Some(graph) = edit::graph_mut(&mut self.flow, &self.scope) {
            graph.comments = comments;
        }
        cx.notify();
    }

    /// A comment drag ended: its change and the nodes' moves as one step.
    pub fn commit_comment_drag(
        &mut self,
        before: Vec<Comment>,
        moves: Vec<(NodeId, geometry::Pos, geometry::Pos)>,
        cx: &mut Context<Self>,
    ) {
        let after = self.graph().comments.clone();
        let moves: Vec<_> = moves.into_iter().filter(|(_, from, to)| from != to).collect();
        let mut edits = Vec::new();
        if before != after {
            edits.push(Edit::SetComments { scope: self.scope.clone(), before, after });
        }
        if !moves.is_empty() {
            edits.push(Edit::Move { scope: self.scope.clone(), moves });
        }
        if edits.is_empty() {
            return;
        }
        self.typing = None;
        self.history.push(if edits.len() == 1 { edits.remove(0) } else { Edit::Batch(edits) });
        self.changed(cx);
    }

    /// A fresh comment id for the shown graph (`c3`).
    pub fn comment_id(&self) -> String {
        let used: BTreeSet<&str> = self.graph().comments.iter().map(|comment| comment.id.as_str()).collect();
        (1..).map(|n| format!("c{n}")).find(|id| !used.contains(id.as_str())).unwrap_or_default()
    }
}

/// Write `flow` to `place` (your store bumps its rev; a project file is
/// saved with a version note).
fn write(place: &Place, flow: &mut Flow, note: Option<&str>) -> std::io::Result<()> {
    match place {
        Place::User(store) => store.save(flow),
        Place::Project(path) => {
            flow.rev += 1;
            dove_flow::project::save_noted(path, flow, note)
        }
    }
}

/// What [`write_checked`] did.
enum Written {
    /// Saved: the file's text now.
    Saved(Option<String>),
    /// Not saved: the file no longer holds what was last read or written of
    /// it. Its text now (`None`: it's gone).
    Changed(Option<String>),
}

/// [`write`], unless the file doesn't hold `seen` any more (`None`: write
/// whatever it holds): something else changed it (a Restore, a pull, a
/// run's "Save to the flow") and writing would undo that.
fn write_checked(place: &Place, flow: &mut Flow, note: Option<&str>, seen: Option<&str>) -> std::io::Result<Written> {
    if let Some(seen) = seen {
        let now = file_of(place, &flow.id).and_then(|file| std::fs::read_to_string(file).ok());
        if now.as_deref() != Some(seen) {
            return Ok(Written::Changed(now));
        }
    }
    write(place, flow, note)?;
    Ok(Written::Saved(file_of(place, &flow.id).and_then(|file| std::fs::read_to_string(file).ok())))
}

/// The file `place` keeps flow `id` in.
fn file_of(place: &Place, id: &dove_flow::model::FlowId) -> Option<PathBuf> {
    match place {
        Place::User(store) => store.path(id),
        Place::Project(path) => Some(path.clone()),
    }
}

/// Whether `a` and `b` are the same flow, whatever rev each was saved at.
pub fn same_flow(a: &Flow, b: &Flow) -> bool {
    Flow { rev: b.rev, ..a.clone() } == *b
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

/// Nudge `at` off any existing node in `graph` so a newly dropped node never
/// stacks invisibly under another card.
fn free_position(graph: &Graph, mut at: geometry::Pos) -> geometry::Pos {
    const STEP: f32 = 40.;
    const NEAR: f32 = 24.;
    for _ in 0..32 {
        let occupied = graph.nodes.iter().any(|node| (node.at[0] - at[0]).abs() < NEAR && (node.at[1] - at[1]).abs() < NEAR);
        if !occupied {
            break;
        }
        at = [at[0] + STEP, at[1] + STEP];
    }
    at
}

/// Convert formal static verification violations (`V01`–`V04`) into clickable
/// editor warning [`Problem`]s with human-readable node titles.
pub fn verification_problems(flow: &Flow, report: &ProofReport) -> Vec<Problem> {
    let split = |raw: &NodeId| -> (Option<SwarmId>, NodeId) {
        if let Some((swarm, node)) = raw.as_str().split_once('/')
            && flow.swarms.contains_key(&SwarmId::new(swarm))
        {
            return (Some(SwarmId::new(swarm)), NodeId::new(node));
        }
        (None, raw.clone())
    };
    let target = |raw: &NodeId| -> Target {
        let (scope, node) = split(raw);
        Target::Node { scope, node }
    };
    let title = |raw: &NodeId| -> String {
        let (scope, node_id) = split(raw);
        let graph = match &scope {
            None => Some(&flow.graph),
            Some(swarm) => flow.swarms.get(swarm).map(|s| &s.graph),
        };
        graph
            .and_then(|g| g.node(&node_id))
            .map(|node| geometry::node_title(&flow.swarms, node))
            .unwrap_or_else(|| node_id.as_str().to_owned())
    };
    let mut out = Vec::with_capacity(report.violations.len());
    for violation in &report.violations {
        let (severity, message, at) = match violation {
            Violation::TaintedSink { sink, sources, .. } => {
                let srcs = sources.iter().map(title).collect::<Vec<_>>().join(", ");
                (
                    Severity::Warning,
                    format!("Safety (V01): untrusted input from {srcs} can reach ‘{}’ without an Ask me or test gate.", title(sink)),
                    vec![target(sink)],
                )
            }
            Violation::MissingApprovalDominance { sink, .. } => (
                Severity::Warning,
                format!("Safety (V02): ‘{}’ can run without an Ask me approval gate in front of it.", title(sink)),
                vec![target(sink)],
            ),
            Violation::ApprovalReplay { gate, reason } => (
                Severity::Warning,
                format!("Safety (V02b): ‘{}’ approval reaches multiple destructive steps ({reason}).", title(gate)),
                vec![target(gate)],
            ),
            Violation::AliasedWorktree { parallel, agents } => {
                let names = agents.iter().map(title).collect::<Vec<_>>().join(", ");
                let mut at: Vec<Target> = agents.iter().map(target).collect();
                let par_target = target(parallel);
                if !at.contains(&par_target) {
                    at.push(par_target);
                }
                (
                    Severity::Warning,
                    format!("Safety (V03): parallel writers ({names}) share the same working tree; turn on Own worktree."),
                    at,
                )
            }
            Violation::StaleTestWitness { sink, mutator, .. } => (
                Severity::Warning,
                format!("Safety (V04): ‘{}’ edits files after tests before ‘{}’ without re-running tests.", title(mutator), title(sink)),
                vec![target(mutator), target(sink)],
            ),
            Violation::MutuallyExclusiveJoin { join, branch, reason, .. } => (
                Severity::Error,
                format!("Liveness (V06): ‘{}’ deadlocks because {reason}.", title(join)),
                vec![target(join), target(branch)],
            ),
            Violation::HeadlessBudgetPause { trigger, reason } => {
                (Severity::Warning, format!("Liveness (V06): ‘{}’ ({reason}).", title(trigger)), vec![target(trigger), Target::Flow])
            }
            Violation::UnmergedWorktreePublish { agent, sink, reason } => (
                Severity::Error,
                format!("Safety (V07): isolated ‘{}’ feeds ‘{}’ with merge set to review ({reason}).", title(agent), title(sink)),
                vec![target(agent), target(sink)],
            ),
            Violation::UngatedWorktreePublish { agent, sink, reason } => (
                Severity::Warning,
                format!(
                    "Safety (V07): isolated ‘{}’ publishes to ‘{}’ without a test, build, check, or Ask me gate ({reason}).",
                    title(agent),
                    title(sink)
                ),
                vec![target(agent), target(sink)],
            ),
            Violation::InvalidOutputSchema { node, reason } => {
                (Severity::Error, format!("Schema (V08): ‘{}’ has an invalid output schema ({reason}).", title(node)), vec![target(node)])
            }
            Violation::UnknownFieldReference { node, field, available, upstream } => {
                let avail = if available.is_empty() { "none".to_owned() } else { available.join(", ") };
                let mut at = vec![target(node)];
                for up in upstream {
                    let t = target(up);
                    if !at.contains(&t) {
                        at.push(t);
                    }
                }
                (
                    Severity::Error,
                    format!(
                        "Schema (V08): ‘{}’ checks field `{field}`, which is not declared in the upstream output schema (available: {avail}).",
                        title(node)
                    ),
                    at,
                )
            }
            Violation::InvalidOwnershipGlob { node, pattern, reason } => (
                Severity::Error,
                format!("Ownership (V09): ‘{}’ has an invalid owns glob `{pattern}` ({reason}).", title(node)),
                vec![target(node)],
            ),
            Violation::OverlappingOwnership { parallel, left, right, left_glob, right_glob } => {
                let mut at = vec![target(left), target(right)];
                let p = target(parallel);
                if !at.contains(&p) {
                    at.push(p);
                }
                (
                    Severity::Error,
                    format!(
                        "Ownership (V09): concurrent ‘{}’ (`{left_glob}`) and ‘{}’ (`{right_glob}`) declare overlapping owns globs.",
                        title(left),
                        title(right)
                    ),
                    at,
                )
            }
        };
        out.push(Problem { severity, code: violation.code(), message, at });
    }
    out
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn dropping_a_node_on_an_existing_one_offsets_it_visibly() {
        let mut graph = Graph::default();
        graph.nodes.push(Node {
            id: NodeId::new("n1"),
            name: String::new(),
            color: None,
            off: false,
            at: [160., 120.],
            kind: NodeKind::OnPrompt,
        });
        assert_eq!(free_position(&graph, [160., 120.]), [200., 160.]);
        assert_eq!(free_position(&graph, [300., 120.]), [300., 120.]);
    }

    #[test]
    fn verification_problems_surface_v03_and_v01_v02_with_make_safe_repair() {
        use dove_flow::model::{AgentNode, Ask, Builtin, PortId, PortRef, ToolGrants, WireKind};
        let mut flow = dove_flow::templates::template("blank").expect("blank template");
        let trig = flow.graph.nodes[0].id.clone();
        let make_writer = |id: &str, role: &str| {
            Node::new(
                NodeId::new(id),
                [200.0, 200.0],
                NodeKind::Agent(AgentNode {
                    role: role.into(),
                    purpose: format!("{role} work"),
                    tools: ToolGrants { builtin: BTreeSet::from([Builtin::EditFiles]), ..Default::default() },
                    ..Default::default()
                }),
            )
        };
        let lead = Node::new(
            NodeId::new("lead"),
            [200.0, 200.0],
            NodeKind::TeamLead(AgentNode { role: "Lead engineer".into(), ..Default::default() }),
        );
        flow.graph.nodes.extend([lead, make_writer("e1", "Engineer 1"), make_writer("e2", "Engineer 2")]);
        flow.graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig, port: PortId::new("then") },
            PortRef { node: NodeId::new("lead"), port: PortId::new("start") },
        ));
        for (ix, id) in ["e1", "e2"].into_iter().enumerate() {
            let mut ask_w = Wire::new(
                WireId::new(format!("a{ix}")),
                WireKind::HandsWorkTo,
                PortRef { node: NodeId::new("lead"), port: PortId::new("hands") },
                PortRef { node: NodeId::new(id), port: PortId::new("task") },
            );
            ask_w.ask = Some(Ask::default());
            flow.graph.wires.push(ask_w);
        }

        let doc = FlowDoc::new(flow.clone(), None);
        assert!(doc.can_make_safe(), "V03 aliased worktree should be flagged and repairable");
        assert!(doc.problems().any(|p| p.code == "V03" && p.severity == Severity::Warning));
        assert!(doc.node_problems(&NodeId::new("e1")).iter().any(|p| p.code == "V03"));

        let repairs = repair_ops(doc.flow(), doc.proof());
        let repaired = apply_make_safe(doc.flow(), &repairs).expect("repair succeeds");
        assert!(repaired.verify_report.is_safe(), "repaired flow should be safe: {:?}", repaired.verify_report.violations);
    }

    #[test]
    fn tidy_layout_edit_removes_card_overlaps_and_inverts_cleanly() {
        use dove_flow::model::{AgentNode, PortId, PortRef, WireKind};
        let mut flow = dove_flow::templates::template("blank").expect("blank template");
        let trig = flow.graph.nodes[0].id.clone();
        // Stack 3 agents on top of the trigger at the exact same coordinates.
        for i in 1..=3 {
            flow.graph.nodes.push(Node::new(
                NodeId::new(format!("a{i}")),
                flow.graph.nodes[0].at,
                NodeKind::Agent(AgentNode { role: format!("Engineer {i}"), ..Default::default() }),
            ));
            flow.graph.wires.push(Wire::new(
                WireId::new(format!("w{i}")),
                WireKind::RunsNext,
                PortRef { node: trig.clone(), port: PortId::new("then") },
                PortRef { node: NodeId::new(format!("a{i}")), port: PortId::new("start") },
            ));
        }

        let original = flow.clone();
        let edit = edit::tidy(&flow, &[], geometry::card_size).expect("stacked cards must produce a tidy edit");
        edit.apply(&mut flow);

        // Verify zero rendered card overlaps using Dove's own geometry::card.
        let cards = geometry::cards(&flow, &flow.graph, false);
        for (i, (na, ca)) in cards.iter().enumerate() {
            let ra = geometry::node_rect(na, ca);
            for (nb, cb) in cards.iter().skip(i + 1) {
                let rb = geometry::node_rect(nb, cb);
                assert!(!ra.intersects(&rb), "overlap after tidy: {} {:?} vs {} {:?}", na.id, ra, nb.id, rb);
            }
        }

        // Verify Undo restores original positions byte-for-byte.
        edit.inverse().apply(&mut flow);
        assert_eq!(flow, original);
    }

    #[test]
    fn verification_problems_surface_v07_v08_v09_with_proper_severities() {
        use dove_flow::model::{
            AgentLimits, AgentNode, Builtin, CommitMessage, Condition, MergeMode, PortId, PortRef, ToolGrants, WireKind,
        };
        use serde_json::json;

        // V07 blocking (UnmergedWorktreePublish) -> Severity::Error; after Make safe -> clean!
        let mut v07 = dove_flow::templates::template("blank").expect("blank template");
        let trig = v07.graph.nodes[0].id.clone();
        v07.graph.nodes.retain(|n| n.id == trig);
        v07.graph.wires.clear();
        v07.graph.nodes.extend([
            Node::new(
                NodeId::new("c"),
                [200.0, 0.0],
                NodeKind::Agent(AgentNode {
                    role: "Coder".into(),
                    tools: ToolGrants { builtin: BTreeSet::from([Builtin::EditFiles]), ..Default::default() },
                    limits: AgentLimits { own_worktree: true, merge: Some(MergeMode::Review), ..Default::default() },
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
                WireId::new("w2"),
                WireKind::RunsNext,
                PortRef { node: NodeId::new("c"), port: PortId::new("then") },
                PortRef { node: NodeId::new("cm"), port: PortId::new("run") },
            ),
        ]);
        let doc = FlowDoc::new(v07, None);
        assert!(doc.problems().any(|p| p.code == "V07" && p.severity == Severity::Error));
        assert!(doc.can_make_safe());
        let repaired = apply_make_safe(doc.flow(), doc.cached_repairs()).expect("V07 make safe succeeds");
        assert!(repaired.verify_report.is_safe(), "{:?}", repaired.verify_report.violations);

        // V08 UnknownFieldReference + V09 InvalidOwnershipGlob -> Severity::Error
        let mut v08_v09 = dove_flow::templates::template("blank").expect("blank template");
        let trig2 = v08_v09.graph.nodes[0].id.clone();
        v08_v09.graph.nodes.retain(|n| n.id == trig2);
        v08_v09.graph.wires.clear();
        v08_v09.graph.nodes.extend([
            Node::new(
                NodeId::new("rev"),
                [200.0, 0.0],
                NodeKind::Agent(AgentNode {
                    role: "Reviewer".into(),
                    output: Some(json!({ "properties": { "verdict": { "type": "string" } } })),
                    limits: AgentLimits { owns: vec!["../bad/**".into()], merge: Some(MergeMode::Patch), ..Default::default() },
                    ..Default::default()
                }),
            ),
            Node::new(
                NodeId::new("br"),
                [400.0, 0.0],
                NodeKind::Branch { condition: Condition::Field { path: "verdcit".into(), equals: json!("ok") } },
            ),
        ]);
        v08_v09.graph.wires.extend([
            Wire::new(
                WireId::new("w1"),
                WireKind::RunsNext,
                PortRef { node: trig2, port: PortId::new("then") },
                PortRef { node: NodeId::new("rev"), port: PortId::new("start") },
            ),
            Wire::new(
                WireId::new("w2"),
                WireKind::RunsNext,
                PortRef { node: NodeId::new("rev"), port: PortId::new("then") },
                PortRef { node: NodeId::new("br"), port: PortId::new("check") },
            ),
            Wire::new(
                WireId::new("w3"),
                WireKind::Results,
                PortRef { node: NodeId::new("rev"), port: PortId::new("result") },
                PortRef { node: NodeId::new("br"), port: PortId::new("value") },
            ),
        ]);
        let doc2 = FlowDoc::new(v08_v09, None);
        assert!(doc2.problems().any(|p| p.code == "V08" && p.severity == Severity::Error));
        assert!(doc2.problems().any(|p| p.code == "V09" && p.severity == Severity::Error));
    }
}
