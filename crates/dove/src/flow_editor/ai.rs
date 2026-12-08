//! Build with AI (137464): the left panel's chat about the flow. What you
//! ask goes to a model with the flow as it is (and the nodes you selected);
//! the model answers with a sentence and the whole changed flow, which goes
//! on the canvas at once as AI's change (dashed purple, "added by AI") and
//! waits for Keep or Undo; the answer lists what changed and what a run
//! costs more or less.

use dove_flow::{
    Flow,
    diff::{self, Mark},
    model::{NodeId, PortId, PortRef, Wire, WireId, WireKind},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{doc::FlowDoc, geometry, models, palette, ui};
use crate::theme::{tokens, with_alpha};

/// The roles whose models build flows, in order.
const ROLE: &str = "worker,lead";

#[derive(Clone, Debug)]
pub enum AiEvent {
    Notice(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// On the canvas, waiting for Keep or Undo.
    Waiting,
    Kept,
    Undone,
    /// A later answer changed the flow again: its Keep or Undo covers this.
    Folded,
}

#[derive(Clone, Debug)]
enum Turn {
    You(String),
    Answer { text: String, changes: Vec<(Mark, String)>, cost: Option<String>, fate: Fate },
    /// The model answered without a flow, or not at all.
    Failed(String),
}

pub struct AiPanel {
    doc: Entity<FlowDoc>,
    input: Entity<TextareaState>,
    turns: Vec<Turn>,
    asking: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AiEvent> for AiPanel {}

/// What the model is told: the flow file's shape, each node kind as JSON
/// with its pins, and how to answer.
pub fn system_prompt(flow: &Flow) -> String {
    let mut kinds = String::new();
    for item in palette::ITEMS {
        let Some(kind) = palette::new_kind(item.id) else { continue };
        let ports = dove_flow::ports::ports(&kind, &flow.swarms);
        let pins = |dir: dove_flow::ports::PortDir| ports.iter().filter(|port| port.dir == dir).map(|port| port.id.to_string()).collect::<Vec<_>>().join(", ");
        kinds.push_str(&format!(
            "- {} ({}): {}\n  pins in: {}; out: {}\n",
            item.label,
            item.hint,
            serde_json::to_string(&kind).unwrap_or_default(),
            pins(dove_flow::ports::PortDir::In),
            pins(dove_flow::ports::PortDir::Out),
        ));
    }
    let wire = Wire::new(
        WireId::new("w1"),
        WireKind::RunsNext,
        PortRef { node: NodeId::new("n1"), port: PortId::new("then") },
        PortRef { node: NodeId::new("n2"), port: PortId::new("start") },
    );
    format!(
        "You edit Dove flows: graphs of nodes (agents, checks, commands, triggers) joined by wires, saved as JSON. \
You get the flow as it is and what the user wants. Answer with one or two plain sentences saying what you built or changed, \
then the whole new flow as JSON in one ```json code block, nothing after it. Keep every node and wire you don't change exactly as it is \
(same ids, places and fields); give new nodes and wires new ids; place new nodes on a 40px grid near the nodes they connect to, \
left to right in the order they run.\n\n\
Node kinds (the \"kind\" object of a node; a node is {{\"id\", \"at\": [x, y], \"kind\", \"name\"}}):\n{kinds}\n\
A wire: {}\n\
Wire kinds: runsNext (then → start/check, what runs next), results (a data pin → inputs, what it gets), handsWorkTo (hands → task, \
\"can ask\": add \"ask\": {{\"purpose\", \"max\"}}). A wire back to an earlier node is a loop: give it \"retry\": the most times it goes back.\n\
Agents' \"model\" is provider/id (or blank for the default); a check asks a model \"question\" and answers yes or no.",
        serde_json::to_string(&wire).unwrap_or_default(),
    )
}

/// The question: the flow, the nodes selected, and the request.
pub fn user_prompt(flow: &Flow, selected: &[String], request: &str) -> String {
    let mut prompt = format!("The flow:\n```json\n{}\n```\n", dove_flow::to_json(flow));
    if !selected.is_empty() {
        prompt.push_str(&format!("\nThe user selected these nodes: {}.\n", selected.join(", ")));
    }
    prompt.push_str(&format!("\nWhat the user wants: {request}"));
    prompt
}

/// The answer's sentence and its flow (`None` without a flow that parses).
pub fn parse_answer(answer: &str) -> (String, Option<Flow>) {
    let Some(start) = answer.find("```") else { return (answer.trim().to_owned(), None) };
    let text = answer[..start].trim().to_owned();
    let rest = &answer[start + 3..];
    let body_start = rest.find('\n').map_or(0, |at| at + 1);
    let body = &rest[body_start..];
    let body = body.find("```").map_or(body, |end| &body[..end]);
    (text, dove_flow::parse(body).ok())
}

/// What an answer changed, the way the answer lists it (137464): each new
/// node with its model, the new wires (a loop back named first), the inputs
/// agents gain, what was taken out (a wire moved to a new node isn't), then
/// the edits the shared diff names (a model, a prompt). `model_name` names a
/// model selector ("Opus 5.5").
pub fn summary(before: &Flow, after: &Flow, found: &diff::FlowDiff, model_name: &dyn Fn(&str) -> String) -> Vec<(Mark, String)> {
    let (old, new) = (&before.graph, &after.graph);
    let title = |flow: &Flow, id: &NodeId| flow.graph.node(id).map_or_else(|| id.as_str().to_owned(), |node| geometry::node_title(&flow.swarms, node));
    let mut lines = Vec::new();
    for node in new.nodes.iter().filter(|node| old.node(&node.id).is_none()) {
        let name = geometry::node_title(&after.swarms, node);
        lines.push((Mark::Added, match models::node_model(&node.kind) {
            Some(model) => format!("{name} node · {}", model_name(&model)),
            None => format!("{name} node"),
        }));
    }
    let same = |a: &Wire, b: &Wire| a.kind == b.kind && a.from == b.from && a.to == b.to;
    let added: Vec<&Wire> = new.wires.iter().filter(|wire| !old.wires.iter().any(|was| same(was, wire))).collect();
    let label = |wire: &Wire| geometry::input_labels(after, new, &[wire]).remove(0);
    if let Some(named) = added.iter().find(|wire| wire.retry.is_some()).or(added.first()) {
        let to = title(after, &named.to.node);
        lines.push((Mark::Added, match added.len() {
            1 => format!("a wire: {} → {to}", label(named)),
            n => format!("{n} wires, including {} → {to}", label(named)),
        }));
    }
    for wire in added.iter().filter(|wire| wire.kind == WireKind::Results && wire.to.port.as_str() == "inputs" && old.node(&wire.to.node).is_some()) {
        lines.push((Mark::Added, format!("{} gets a {} input", title(after, &wire.to.node), label(wire))));
    }
    for node in old.nodes.iter().filter(|node| new.node(&node.id).is_none()) {
        lines.push((Mark::Removed, format!("{} node", geometry::node_title(&before.swarms, node))));
    }
    let removed = old
        .wires
        .iter()
        .filter(|wire| !new.wires.iter().any(|now| same(wire, now)))
        .filter(|wire| new.node(&wire.from.node).is_some() && new.node(&wire.to.node).is_some())
        .filter(|wire| !added.iter().any(|now| now.from == wire.from))
        .count();
    match removed {
        0 => {}
        1 => lines.push((Mark::Removed, "a wire".to_owned())),
        n => lines.push((Mark::Removed, format!("{n} wires"))),
    }
    lines.extend(found.changes.iter().filter(|change| change.mark == Mark::Changed).map(|change| (change.mark, change.title.clone())));
    lines
}

/// A change's mark as the answer draws it.
fn mark_sign(mark: Mark) -> &'static str {
    match mark {
        Mark::Added => "+",
        Mark::Changed => "~",
        Mark::Removed => "−",
    }
}

impl AiPanel {
    pub fn new(doc: Entity<FlowDoc>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5).submit_on_enter(true).placeholder("Describe a change to this flow"));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this: &mut Self, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.send(window, cx);
            }
        })];
        Self { doc, input, turns: Vec::new(), asking: None, _subscriptions: subscriptions }
    }

    /// Put `text` in the box and give it the keys ("Ask AI to change this node").
    pub fn focus_with(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            if !text.is_empty() {
                input.set_value(text.to_owned(), window, cx);
            }
            input.focus(window, cx);
        });
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.ask(text, cx);
    }

    /// Ask the model for `request` against the flow as it is now.
    pub fn ask(&mut self, request: String, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            return;
        }
        let doc = self.doc.read(cx);
        let before = doc.flow().clone();
        let selected: Vec<String> = doc
            .selection()
            .nodes
            .iter()
            .filter_map(|id| doc.node(id))
            .map(|node| format!("{} ({})", node.id, geometry::node_title(&before.swarms, node)))
            .collect();
        let system = system_prompt(&before);
        let prompt = user_prompt(&before, &selected, &request);
        self.turns.push(Turn::You(request));
        let work = cx.background_executor().spawn(async move { dove_agents::native::complete(ROLE, &system, &prompt) });
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = work.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = None;
                match answer {
                    Ok(answer) => this.answered(&answer, before, cx),
                    Err(err) => this.turns.push(Turn::Failed(format!("The model couldn't answer: {err:#}"))),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn answered(&mut self, answer: &str, before: Flow, cx: &mut Context<Self>) {
        let (text, flow) = parse_answer(answer);
        let Some(mut after) = flow else {
            self.turns.push(Turn::Failed(if text.is_empty() { "The answer had no flow in it. Nothing changed.".to_owned() } else { format!("{text}\n\nIt sent no flow, so nothing changed.") }));
            return;
        };
        let now = self.doc.read(cx).flow().clone();
        after.id = now.id.clone();
        after.rev = now.rev;
        if after.name.trim().is_empty() {
            after.name = now.name.clone();
        }
        let found = diff::diff(&before, &after, &|selector| models::label(selector).0);
        if found.is_empty() {
            self.turns.push(Turn::Answer { text, changes: Vec::new(), cost: None, fate: Fate::Kept });
            return;
        }
        let delta = models::run_cost(&after) - models::run_cost(&before);
        let cost = (delta.abs() >= 0.005).then(|| format!("about {} {} a run", ui::money(delta.abs()), if delta > 0. { "more" } else { "less" }));
        let mut changes = summary(&before, &after, &found, &|selector| models::label(selector).0);
        if changes.is_empty() {
            changes = found.changes.iter().map(|change| (change.mark, change.title.clone())).collect();
        }
        for turn in &mut self.turns {
            if let Turn::Answer { fate: fate @ Fate::Waiting, .. } = turn {
                *fate = Fate::Folded;
            }
        }
        self.doc.update(cx, |doc, cx| doc.apply_ai(after, cx));
        self.turns.push(Turn::Answer { text, changes, cost, fate: Fate::Waiting });
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        if let Some(Err(err)) = self.doc.update(cx, |doc, cx| doc.keep_ai(cx)) {
            cx.emit(AiEvent::Notice(format!("Kept, but not saved: {err}").into()));
        }
        self.settle(Fate::Kept, cx);
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.doc.update(cx, |doc, cx| doc.undo_ai(cx));
        self.settle(Fate::Undone, cx);
    }

    fn settle(&mut self, to: Fate, cx: &mut Context<Self>) {
        for turn in &mut self.turns {
            if let Turn::Answer { fate, .. } = turn
                && matches!(fate, Fate::Waiting | Fate::Folded)
            {
                *fate = to;
            }
        }
        cx.notify();
    }

    #[cfg(automation)]
    pub fn automation_state(&self) -> serde_json::Value {
        serde_json::json!({
            "turns": self.turns.len(),
            "asking": self.asking.is_some(),
            "last": self.turns.last().map(|turn| match turn {
                Turn::You(text) => serde_json::json!({ "you": text }),
                Turn::Answer { text, changes, cost, fate } => serde_json::json!({ "answer": text, "changes": changes.iter().map(|(_, title)| title).collect::<Vec<_>>(), "cost": cost, "fate": format!("{fate:?}") }),
                Turn::Failed(text) => serde_json::json!({ "failed": text }),
            }),
        })
    }
}

impl Render for AiPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        // The doc's change may have been kept or undone elsewhere (Ctrl Z).
        if self.doc.read(cx).ai().is_none() && self.turns.iter().any(|turn| matches!(turn, Turn::Answer { fate: Fate::Waiting, .. })) {
            for turn in &mut self.turns {
                if let Turn::Answer { fate: fate @ (Fate::Waiting | Fate::Folded), .. } = turn {
                    *fate = Fate::Undone;
                }
            }
        }
        let mut chat = v_flex().w_full().gap(px(12.)).px(px(12.)).pt(px(14.));
        if self.turns.is_empty() {
            chat = chat.child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(t.text_muted)
                    .child("Say what the flow should do, or what to change: \"after the coder, have opus check the diff\". Select nodes first to talk about them."),
            );
        }
        for (ix, turn) in self.turns.iter().enumerate() {
            chat = chat.child(match turn {
                Turn::You(text) => h_flex().w_full().justify_end().child(
                    div()
                        .max_w(px(200.))
                        .px(px(11.))
                        .py(px(8.))
                        .rounded(px(11.))
                        .bg(with_alpha(t.blue, 0x29))
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .text_color(t.text)
                        .child(text.clone()),
                ),
                Turn::Failed(text) => div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_muted).child(text.clone()),
                Turn::Answer { text, changes, cost, fate } => {
                    let mut answer = v_flex().w_full().gap(px(7.)).child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(text.clone()));
                    if !changes.is_empty() && *fate != Fate::Kept {
                        let mut list = v_flex()
                            .w_full()
                            .gap(px(4.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(8.))
                            .bg(with_alpha(t.purple, 0x12))
                            .border_1()
                            .border_color(with_alpha(t.purple, 0x4d))
                            .when(*fate == Fate::Undone, |list| list.opacity(0.5));
                        for (mark, title) in changes {
                            let color = match mark {
                                Mark::Added => t.green,
                                Mark::Changed => t.yellow,
                                Mark::Removed => t.red,
                            };
                            list = list.child(
                                h_flex()
                                    .items_start()
                                    .gap(px(7.))
                                    .child(div().w(px(8.)).font_family(t.mono_font.clone()).text_size(px(12.)).text_color(color).child(mark_sign(*mark)))
                                    .child(div().flex_1().text_size(px(12.)).line_height(px(16.)).text_color(t.text_secondary).child(title.clone())),
                            );
                        }
                        if let Some(cost) = cost {
                            list = list.child(
                                h_flex()
                                    .gap(px(7.))
                                    .child(div().w(px(8.)).font_family(t.mono_font.clone()).text_size(px(12.)).text_color(t.text_muted).child("$"))
                                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(t.text_secondary).child(cost.clone())),
                            );
                        }
                        answer = answer.child(list);
                    }
                    answer = answer.child(match fate {
                        Fate::Waiting => h_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(ui::outline(("flow-ai-undo", ix), "Undo", None, &t).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.undo(cx))))
                            .child(div().flex_1())
                            .child(ui::white(("flow-ai-keep", ix), "Keep", None, &t).h(px(21.)).rounded(px(6.)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.keep(cx))))
                            .into_any_element(),
                        Fate::Kept | Fate::Undone => h_flex()
                            .flex_none()
                            .h(px(22.))
                            .px(px(8.))
                            .gap(px(6.))
                            .rounded(px(6.))
                            .bg(t.veil(0x0a))
                            .child(Icon::new(if *fate == Fate::Kept { IconName::Check } else { IconName::Undo2 }).size(px(14.)).text_color(if *fate == Fate::Kept { t.green } else { t.text_muted }))
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if *fate == Fate::Kept { "Kept" } else { "Undone" }))
                            .into_any_element(),
                        Fate::Folded => div().into_any_element(),
                    });
                    answer
                }
            });
        }
        if self.asking.is_some() {
            chat = chat.child(
                h_flex()
                    .gap(px(6.))
                    .child(Icon::new(IconName::LoaderCircle).size(px(13.)).text_color(t.purple))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child("Building…")),
            );
        }
        let selected = self.doc.read(cx).selection().nodes.len();
        let hint = match selected {
            0 => "or select nodes first".to_owned(),
            1 => "about the selected node".to_owned(),
            n => format!("about the {n} selected nodes"),
        };
        v_flex()
            .size_full()
            .child(div().id("flow-ai-chat").flex_1().min_h_0().overflow_y_scroll().child(chat))
            .child(
                div().flex_none().p(px(12.)).child(
                    v_flex()
                        .w_full()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(10.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.veil(0x1a))
                        .child(Textarea::new(&self.input).appearance(false).px_0().py_0().text_size(px(12.5)))
                        .child(
                            h_flex()
                                .w_full()
                                .child(div().text_size(px(11.)).text_color(t.text_faint).child(hint))
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .id("flow-ai-send")
                                        .size(px(26.))
                                        .rounded(px(7.))
                                        .bg(t.primary)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .when(self.asking.is_some(), |button| button.opacity(0.5))
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx)))
                                        .child(Icon::new(IconName::ArrowUp).size(px(14.)).text_color(t.on_primary)),
                                ),
                        ),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn an_answer_gives_its_sentence_and_its_flow() {
        let flow = dove_flow::templates::template("blank").expect("the blank template");
        let answer = format!("Added a check.\n\n```json\n{}\n```\n", dove_flow::to_json(&flow));
        let (text, parsed) = parse_answer(&answer);
        assert_eq!(text, "Added a check.");
        assert_eq!(parsed.map(|parsed| parsed.graph.nodes.len()), Some(flow.graph.nodes.len()));
        let (text, parsed) = parse_answer("I can't do that.");
        assert_eq!(text, "I can't do that.");
        assert!(parsed.is_none());
    }

    #[test]
    fn the_model_is_told_every_kind_it_can_add() {
        let flow = dove_flow::templates::template("blank").expect("the blank template");
        let prompt = system_prompt(&flow);
        for item in palette::ITEMS.iter().filter(|item| palette::new_kind(item.id).is_some()) {
            assert!(prompt.contains(item.label), "{} is missing", item.label);
        }
    }

    #[test]
    fn an_added_check_reads_as_its_node_its_wires_and_the_input_it_gives() {
        use dove_flow::model::{Condition, Node, NodeKind};
        let before = dove_flow::gallery::gallery("reverse-a-function").expect("the gallery flow");
        let mut after = before.clone();
        let mut safe = Node::new(
            NodeId::new("safe"),
            [700., 300.],
            NodeKind::Branch { condition: Condition::Judge { question: "Is this diff free of unsafe code?".into(), model: "anthropic/claude-opus-5-5".into() } },
        );
        safe.name = "Safe?".into();
        after.graph.nodes.push(safe);
        after.graph.wires.retain(|wire| !(wire.from.node.as_str() == "coder" && wire.from.port.as_str() == "then"));
        let wire = |id: &str, kind: WireKind, from: &str, to: &str| {
            let end = |at: &str| {
                let (node, port) = at.split_once('.').unwrap();
                PortRef { node: NodeId::new(node), port: PortId::new(port) }
            };
            Wire::new(WireId::new(id), kind, end(from), end(to))
        };
        let mut back = wire("s4", WireKind::RunsNext, "safe.no", "coder.start");
        back.retry = Some(3);
        after.graph.wires.extend([
            wire("s1", WireKind::RunsNext, "coder.then", "safe.check"),
            wire("s2", WireKind::Results, "coder.result", "safe.value"),
            wire("s3", WireKind::RunsNext, "safe.yes", "report.report"),
            back,
            wire("s5", WireKind::Results, "safe.reason", "coder.inputs"),
        ]);
        let name = |selector: &str| selector.rsplit('/').next().unwrap_or(selector).to_owned();
        let found = diff::diff(&before, &after, &name);
        let lines = summary(&before, &after, &found, &name);
        assert_eq!(
            lines[..3],
            [
                (Mark::Added, "Safe? node · claude-opus-5-5".to_owned()),
                (Mark::Added, "5 wires, including no → Coder".to_owned()),
                (Mark::Added, "Coder gets a reason input".to_owned()),
            ]
        );
        assert!(lines.iter().all(|(mark, _)| *mark != Mark::Removed), "the wire moved onto Safe? isn't taken out: {lines:?}");
    }
}
