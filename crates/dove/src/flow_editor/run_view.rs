//! The live run of a Flock flow (`design/app/flock-flow-swarms-live.png`): a
//! block of the Orchestration view (`dove.orchestration.flow`) that draws
//! the session's flow with the editor's canvas in read-only run mode, fed
//! from the session's [`FlowView`] (the runtime's `Event::Flow`s).
//!
//! - The header: the flow's name and "your flow · running", then the status
//!   pill "Running · 1m 12s · 11 agents · $0.84 of $10" with the budget bar,
//!   Open chat and Stop. A spent budget turns it amber and offers "Continue
//!   up to $15 / $20", any amount, and "Stop the run" (`Command::SetRunBudget`,
//!   `Command::Cancel`); the same question waits in Needs you.
//! - The canvas: node rings and chips per state, copies, a swarm's "9 of 12
//!   done · $0.31", wire pills that fade after 4 s, pending paths dimmed;
//!   double-click a swarm to enter it (Esc leaves), an agent to open its own
//!   chat in the agents panel.
//!
//! Frames: the clock ticks once a second, only while a run goes and the
//! window is active; the canvas animates only while a node runs. Idle,
//! finished or in the background: none.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{BudgetState, NodeState, RunOutcome};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    canvas::{CanvasEvent, FlowCanvas, NodeRun, RunOverlay, WirePulse},
    doc::FlowDoc,
};
use crate::{
    agents::{AgentSession, FlowView, RunView, usd},
    display_fmt::format_spaced_elapsed,
    kit::panel::{action_button, header_tile},
    panes::{PaneDeps, common::remove_later, orchestration::Orchestration},
    theme::{Tokens, tokens},
};

pub(crate) const FLOW_PANEL: &str = "dove.orchestration.flow";

/// The clock's tick while a run goes.
const TICK: Duration = Duration::from_secs(1);
const BUDGET_BAR: f32 = 116.;

/// The header's status: what the pill says and how it is coloured.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub text: String,
    pub tone: Tone,
    /// Spent of the limit (0..=1) for the bar; `None` without a budget.
    pub budget: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Running,
    Paused,
    Done,
    Failed,
}

/// "Running · 1m 12s · 11 agents · $0.84 of $10", "Paused · $10.02 of $10",
/// "Done · 1m 40s · 11 agents · $1.20", "Failed: …", "Stopped · …".
pub fn status(run: &RunView, now: Instant) -> Status {
    let agents = match run.agents.len() {
        1 => "1 agent".to_string(),
        n => format!("{n} agents"),
    };
    let spend = match run.limit_usd {
        Some(limit) => format!("{} of {}", usd(run.spent_usd), usd(limit)),
        None => usd(run.spent_usd),
    };
    let budget = run.limit_usd.filter(|limit| *limit > 0.).map(|limit| (run.spent_usd / limit).clamp(0., 1.) as f32);
    let elapsed = format_spaced_elapsed(run.elapsed(now));
    let (text, tone) = match &run.finished {
        Some(finished) => match &finished.outcome {
            RunOutcome::Success => (format!("Done · {elapsed} · {agents} · {}", usd(finished.cost_usd)), Tone::Done),
            RunOutcome::Failure(why) => (format!("Failed: {why} · {elapsed} · {}", usd(finished.cost_usd)), Tone::Failed),
            RunOutcome::Stopped => (format!("Stopped · {elapsed} · {agents} · {}", usd(finished.cost_usd)), Tone::Failed),
        },
        None if run.replayed => ("Last run, as the chat was left".to_string(), Tone::Done),
        None if run.budget == BudgetState::Paused => (format!("Paused · spent {spend}"), Tone::Paused),
        None => (format!("Running · {elapsed} · {agents} · {spend}"), Tone::Running),
    };
    Status { text, tone, budget }
}

/// The canvas's overlay from the run: node states, copies, progress, spend
/// and the pills still showing at `now`. While the run goes, the top
/// level's nodes it hasn't reached (in `graph`, triggers and comments
/// aside) read "queued" and dim, as 138643's Enough?, Coder, Run tests and
/// Report to you do.
pub fn overlay(run: &RunView, graph: Option<&dove_flow::model::Graph>, now: Instant) -> RunOverlay {
    let mut nodes: std::collections::HashMap<Arc<str>, NodeRun> = run
        .nodes
        .iter()
        .map(|(path, node)| {
            (
                path.clone(),
                NodeRun {
                    state: node.state.clone(),
                    detail: node.detail.clone(),
                    copies: node.copies.clone(),
                    progress: node.progress,
                    spend: (node.spend_usd > 0.).then_some(node.spend_usd),
                    ..NodeRun::default()
                },
            )
        })
        .collect();
    if run.live()
        && let Some(graph) = graph
    {
        for node in &graph.nodes {
            let waits = !node.kind.is_trigger();
            if waits && !nodes.contains_key(node.id.as_str()) {
                nodes.insert(node.id.as_str().into(), NodeRun { state: NodeState::Queued, ..NodeRun::default() });
            }
        }
    }
    RunOverlay {
        nodes,
        pulses: run
            .live_pulses(now)
            .map(|pulse| WirePulse { wire: pulse.wire.clone(), label: pulse.label.clone(), since: pulse.at })
            .collect(),
        ..RunOverlay::default()
    }
}

/// The amounts a paused run offers to continue up to: 1.5× and 2× its limit.
pub fn continue_options(limit: f64) -> [f64; 2] {
    let round = |amount: f64| if amount >= 10. { amount.round() } else { (amount * 100.).round() / 100. };
    [round(limit * 1.5), round(limit * 2.)]
}

/// `$12.50`, `12.5`, `12` → 12.5 / 12; `None` for anything else.
pub fn parse_amount(text: &str) -> Option<f64> {
    let amount: f64 = text.trim().trim_start_matches('$').trim().parse().ok()?;
    (amount.is_finite() && amount > 0.).then_some(amount)
}

pub struct FlowRunPanel {
    deps: PaneDeps,
    orchestration: Option<Entity<Orchestration>>,
    /// The canvas over the flow as it runs: (flow id, rev) it was built for.
    canvas: Option<((Arc<str>, u32), Entity<FlowCanvas>, Entity<FlowDoc>)>,
    /// The FlowView change the canvas was last fed.
    fed: Option<u64>,
    amount: Entity<InputState>,
    focus_handle: FocusHandle,
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _canvas_subscription: Option<Subscription>,
}

impl FlowRunPanel {
    pub fn new(deps: PaneDeps, orchestration: Option<Entity<Orchestration>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let amount = cx.new(|cx| InputState::new(window, cx).placeholder("$ amount"));
        let mut subscriptions = vec![cx.subscribe(&amount, |this, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.continue_with_typed(cx);
            }
        })];
        if let Some(orchestration) = &orchestration {
            let session = orchestration.read(cx).session().clone();
            subscriptions.push(cx.observe(&session, |this, _, cx| this.sync(cx)));
        }
        let mut this = Self {
            deps,
            orchestration,
            canvas: None,
            fed: None,
            amount,
            focus_handle: cx.focus_handle(),
            ticker: None,
            _subscriptions: subscriptions,
            _canvas_subscription: None,
        };
        this.sync(cx);
        this
    }

    fn session(&self, cx: &App) -> Option<Entity<AgentSession>> {
        Some(self.orchestration.as_ref()?.read(cx).session().clone())
    }

    /// Follow the session's flow: a new canvas for another flow (or rev),
    /// the run's overlay when it changed.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let (changes, key, flow, overlay) = {
            let Some(view) = session.read(cx).flow() else { return };
            let overlay =
                view.run.as_ref().map(|run| overlay(run, view.flow.as_deref().map(|flow| &flow.graph), Instant::now())).unwrap_or_default();
            (view.changes, (view.id.clone(), view.rev), view.flow.clone(), overlay)
        };
        if self.fed == Some(changes) {
            return;
        }
        self.fed = Some(changes);
        if self.canvas.as_ref().is_none_or(|(built, ..)| *built != key)
            && let Some(flow) = flow
        {
            let doc = cx.new(|_| FlowDoc::new((*flow).clone(), None));
            let canvas = cx.new(|cx| FlowCanvas::run_view(doc.clone(), cx));
            self._canvas_subscription = Some(cx.subscribe(&canvas, |this, _, event: &CanvasEvent, cx| {
                if let CanvasEvent::OpenCopy { agent } = event {
                    this.open_copy_chat(agent.clone(), cx);
                }
            }));
            self.canvas = Some((key, canvas, doc));
        }
        if let Some((_, canvas, _)) = &self.canvas {
            canvas.update(cx, |canvas, cx| canvas.set_run(overlay, cx));
        }
        cx.notify();
    }

    /// An agent copy's own chat in the agents panel, by its id or name.
    fn open_copy_chat(&self, agent: Arc<str>, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let name: Arc<str> = session
            .read(cx)
            .subagents()
            .iter()
            .find(|sub| sub.id == agent || sub.name.as_str() == &*agent)
            .map_or(agent, |sub| sub.name.as_str().into());
        let workspace = self.deps.workspace.clone();
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, Some(name), window, cx));
                });
            }
        });
    }

    fn open_chat(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_session(session, window, cx));
        });
    }

    fn stop(&self, cx: &mut Context<Self>) {
        if let Some(session) = self.session(cx) {
            session.update(cx, |session, cx| session.cancel(cx));
        }
    }

    fn continue_to(&self, limit: f64, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else { return };
        let Some(run) = session.read(cx).flow().and_then(|flow| flow.run.as_ref()).map(|run| run.id.clone()) else { return };
        session.update(cx, |session, cx| session.set_run_budget(run, Some(limit), cx));
    }

    fn continue_with_typed(&mut self, cx: &mut Context<Self>) {
        let text = self.amount.read(cx).value().to_string();
        if let Some(amount) = parse_amount(&text) {
            self.continue_to(amount, cx);
        }
    }

    /// The clock ticks only while a run goes and the window is active.
    fn sync_ticker(&mut self, running: bool, active: bool, cx: &mut Context<Self>) {
        if !(running && active) {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let going = this
                    .update(cx, |this, cx| {
                        let running = this.session(cx).and_then(|session| session.read(cx).flow().map(FlowView::running)).unwrap_or(false);
                        if running {
                            // Pills fade on the canvas's own timer; this is the clock.
                            cx.notify();
                        } else {
                            this.ticker = None;
                        }
                        running
                    })
                    .unwrap_or(false);
                if !going {
                    return;
                }
            }
        }));
    }

    fn render_status(&self, run: &RunView, t: &Tokens, _cx: &mut Context<Self>) -> AnyElement {
        let status = status(run, Instant::now());
        let color = match status.tone {
            Tone::Running => t.accent,
            Tone::Paused => t.warning,
            Tone::Done => t.status_done,
            Tone::Failed => t.danger,
        };
        let pill = h_flex()
            .flex_none()
            .h(px(26.))
            .gap(px(8.))
            .pl(px(12.))
            .pr(px(10.))
            .rounded_full()
            .border_1()
            .border_color(color.opacity(0.45))
            .bg(color.opacity(0.10))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(color))
            .child(div().text_size(px(12.5)).text_color(color).child(status.text))
            .children(status.budget.map(|spent| {
                div()
                    .ml(px(4.))
                    .w(px(BUDGET_BAR))
                    .h(px(4.))
                    .rounded_full()
                    .bg(t.text.opacity(0.10))
                    .child(div().h_full().w(px(BUDGET_BAR * spent)).rounded_full().bg(color))
            }));
        pill.into_any_element()
    }

    /// A paused run's strip under the header: "Paused · spent $0.20 of
    /// $0.15 budget", Continue up to 1.5× (primary) and 2×, any amount, Stop
    /// the run. `None` unless the run waits on its budget.
    fn render_pause_strip(&self, run: &RunView, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !(run.live() && run.budget == BudgetState::Paused) {
            return None;
        }
        let limit = run.limit_usd.unwrap_or(run.spent_usd);
        let mut row = h_flex()
            .w_full()
            .flex_none()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .bg(t.warning.opacity(0.12))
            .border_b_1()
            .border_color(t.warning.opacity(0.35))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(t.warning))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).text_color(t.warning).child(format!(
                "Paused · spent {} of {} budget",
                usd(run.spent_usd),
                usd(limit)
            )));
        for (ix, amount) in continue_options(limit).into_iter().enumerate() {
            row = row.child(
                action_button(("flow-run-continue", ix), format!("Continue up to {}", usd(amount)), ix == 0, t)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.continue_to(amount, cx))),
            );
        }
        Some(
            row.child(div().flex_none().w(px(92.)).child(Input::new(&self.amount).small()))
                .child(
                    action_button("flow-run-stop-run", "Stop the run", false, t)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx))),
                )
                .into_any_element(),
        )
    }
}

impl EventEmitter<PanelEvent> for FlowRunPanel {}

impl Focusable for FlowRunPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for FlowRunPanel {
    fn panel_name(&self) -> &'static str {
        FLOW_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.orchestration.is_some()
    }

    fn on_added_to(&mut self, _: WeakEntity<gpui_kit::component::dock::TabGroup>, window: &mut Window, cx: &mut Context<Self>) {
        if self.orchestration.is_none() {
            remove_later(&self.deps, cx.entity(), window, cx);
        }
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(FLOW_PANEL)
    }
}

impl Panel for FlowRunPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(SharedString::new_static("Flock flow"))
    }

    /// The flow's name over "your flow · running".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let (name, meta) = match self.session(cx).and_then(|session| {
            session.read(cx).flow().map(|flow| {
                let state = match &flow.run {
                    Some(run) if run.live() && run.budget == BudgetState::Paused => "paused",
                    Some(run) if run.live() => "running",
                    Some(run) if run.replayed => "last run",
                    Some(_) => "finished",
                    None => "ready",
                };
                let whose = if flow.is_off() {
                    "single agent"
                } else if flow.is_builtin() {
                    "built in"
                } else {
                    "your flow"
                };
                let name = if flow.is_off() {
                    dove_flow::default::OFF_NAME.to_string()
                } else if flow.is_builtin() || flow.name.is_empty() {
                    "Flock (default)".to_string()
                } else {
                    flow.name.clone()
                };
                (name, format!("{whose} · {state}"))
            })
        }) {
            Some(found) => found,
            None => ("Flock flow".into(), "waiting for the session".into()),
        };
        // Inside a swarm: "Research + build › Research swarm" (Esc goes back).
        let name = match &self.canvas {
            Some((_, _, doc)) => {
                let doc = doc.read(cx);
                let mut crumb = name;
                let mut graph = &doc.flow().graph;
                for step in doc.scope() {
                    let Some(dove_flow::model::NodeKind::Swarm { swarm }) = graph.node(step).map(|node| &node.kind) else { break };
                    let Some(inner) = doc.flow().swarms.get(swarm) else { break };
                    crumb.push_str(" › ");
                    crumb.push_str(&inner.name);
                    graph = &inner.graph;
                }
                crumb
            }
            None => name,
        };
        h_flex().gap(px(9.)).child(header_tile(IconName::Workflow, &t)).child(
            v_flex()
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name))
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(meta)),
        )
    }

    /// The status pill, Open chat and Stop.
    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let session = self.session(cx)?;
        let run = session.read(cx).flow().and_then(|flow| flow.run.clone());
        let running = run.as_ref().is_some_and(|run| run.live());
        // Paused, "Stop the run" sits with the continue options instead.
        let paused = run.as_ref().is_some_and(|run| run.live() && run.budget == BudgetState::Paused);
        self.sync_ticker(running, window.is_window_active(), cx);
        let hover = t.hover_bg;
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px(px(14.))
                .py(px(5.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border_strong)
                .text_size(px(12.5))
                .text_color(t.text)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(label)
        };
        Some(
            h_flex()
                .gap(px(8.))
                .children(run.as_ref().map(|run| self.render_status(run, &t, cx)))
                .child(
                    button("flow-run-open-chat", "Open chat")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_chat(window, cx))),
                )
                .when(running && !paused, |row| {
                    row.child(button("flow-run-stop", "Stop").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx))))
                }),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for FlowRunPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root = v_flex().id("flow-run").track_focus(&self.focus_handle).size_full().font_family(t.ui_font.clone());
        let run = self.session(cx).and_then(|session| session.read(cx).flow().and_then(|flow| flow.run.clone()));
        let strip = run.as_ref().and_then(|run| self.render_pause_strip(run, &t, cx));
        match self.canvas.as_ref().map(|(_, canvas, _)| canvas.clone()) {
            Some(canvas) => root.children(strip).child(div().flex_1().min_h_0().w_full().child(canvas)),
            None => {
                let text = match self.session(cx).and_then(|session| session.read(cx).flow().and_then(|flow| flow.error.clone())) {
                    Some(error) => format!("This chat's Flock flow can't be drawn: {error}"),
                    None => "The Flock flow shows here once the session names it.".to_string(),
                };
                root.child(
                    v_flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .child(Icon::new(IconName::Workflow).size(px(20.)).text_color(t.line_number))
                        .child(div().text_size(px(12.5)).text_color(t.text_muted).child(text)),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_agents::{ChosenBy, FlowEvent, Pulse};

    fn view() -> Option<FlowView> {
        let file = include_str!("../../../dove-flow/tests/fixtures/research-build.dove-flow");
        let mut view = None;
        FlowView::apply(
            &mut view,
            FlowEvent::Loaded {
                flow: "rb".into(),
                name: "Research + build".into(),
                rev: 3,
                chosen_by: ChosenBy::Project,
                file: file.into(),
            },
            Instant::now(),
        );
        view
    }

    #[test]
    fn the_header_reads_as_the_design() {
        let now = Instant::now();
        let mut view = view();
        let run: Arc<str> = "r".into();
        let events = vec![
            FlowEvent::RunStarted { run: run.clone(), trigger: "n1".into(), at: 0, budget_usd: Some(10.) },
            FlowEvent::Copy { run: run.clone(), node: "n3/s3".into(), agent: "Researcher".into(), state: NodeState::Running },
            FlowEvent::Copy { run: run.clone(), node: "n3/s3".into(), agent: "Researcher-2".into(), state: NodeState::Running },
            FlowEvent::Spend { run: run.clone(), node: Some("n3".into()), node_usd: 0.31, total_usd: 0.84 },
            FlowEvent::Wire { run: run.clone(), wire: "w5".into(), pulse: Pulse::Result, label: "findings · 3 docs".into() },
            FlowEvent::Progress { run: run.clone(), node: "n3".into(), done: 9, total: 12 },
        ];
        for event in events {
            FlowView::apply(&mut view, event, now);
        }
        let current = view.as_ref().unwrap().run.as_ref().unwrap();
        let mut current = current.clone();
        current.started = now - Duration::from_secs(72);
        let shown = status(&current, now);
        assert_eq!(shown.text, "Running · 1m 12s · 2 agents · $0.84 of $10");
        assert_eq!(shown.tone, Tone::Running);
        assert!((shown.budget.unwrap() - 0.084).abs() < 1e-4);

        let overlay = overlay(&current, view.as_ref().unwrap().flow.as_deref().map(|flow| &flow.graph), now);
        assert_eq!(overlay.nodes["n3"].progress, Some((9, 12)));
        assert_eq!(overlay.nodes["n6"].state, NodeState::Queued, "the Synthesizer waits its turn");
        assert_eq!(overlay.nodes["n3"].spend, Some(0.31));
        assert_eq!(overlay.nodes["n3/s3"].copies.len(), 2);
        assert_eq!(overlay.pulses.len(), 1);
        assert_eq!(overlay.pulses[0].label, "findings · 3 docs");
        assert!(super::overlay(&current, None, now + Duration::from_secs(5)).pulses.is_empty(), "pills gone after 4 s");

        current.budget = BudgetState::Paused;
        current.spent_usd = 10.02;
        assert_eq!(status(&current, now).text, "Paused · spent $10.02 of $10");
        assert_eq!(status(&current, now).tone, Tone::Paused);

        current.finished =
            Some(crate::agents::Finished { outcome: RunOutcome::Success, cost_usd: 1.2, duration: Duration::from_secs(100), files: None });
        assert_eq!(status(&current, now).text, "Done · 1m 40s · 2 agents · $1.20");
        current.finished.as_mut().unwrap().duration = Duration::from_secs(3659);
        assert_eq!(status(&current, now).text, "Done · 1h 00m · 2 agents · $1.20");
    }

    #[test]
    fn continuing_offers_one_and_a_half_and_twice_the_limit() {
        assert_eq!(continue_options(10.), [15., 20.]);
        assert_eq!(continue_options(0.05), [0.08, 0.1]);
        assert_eq!(parse_amount("$12.50"), Some(12.5));
        assert_eq!(parse_amount(" 30 "), Some(30.));
        assert_eq!(parse_amount("-3"), None);
        assert_eq!(parse_amount("lots"), None);
    }
}
