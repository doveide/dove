//! The Workers block of the orchestration view (`pane-workers`): the run's
//! workers as a List of cards (the default), a Graph (Plan → workers →
//! Judge → Merge) or a Timeline (a Gantt of their spans), picked in the
//! header's segmented control.

use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::Subagent;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Orchestration, WORKERS_PANEL, WorkerView, files_label, header_title,
    model::{self, CARD_W, NODE_H, NODE_W, Phase, Progress},
    phase_color,
};
use crate::{
    agents::AgentSession,
    display_fmt::{format_cost, format_spaced_elapsed},
    kit::brand::flock_logo,
    motion,
    panes::{PaneDeps, SELECT_EASE, common::remove_later, ease, ease_id, mix},
    theme::{Tokens, tokens},
};

/// Graph cards: with their footer line, and without (finished).
const CARD_H: f32 = 112.;
const CARD_H_DONE: f32 = 92.;
/// How long switching views fades the new one in.
const VIEW_EASE: Duration = Duration::from_millis(180);
/// One sweep of a busy worker's bar.
const SWEEP: Duration = Duration::from_millis(1400);
/// The timeline's name column.
const NAME_W: f32 = 132.;

/// What a card shows of one worker, gathered once per draw.
struct Card {
    name: Arc<str>,
    phase: Phase,
    task: SharedString,
    /// The pill: the phase, what it waits on, or its held change.
    pill: (SharedString, Hsla),
    /// Where it works: its copy's branch, a copy that is gone, or the tree.
    place: (IconName, SharedString),
    progress: Progress,
    footer: SharedString,
    /// When it started and, once finished, ended.
    span: Option<(Instant, Option<Instant>)>,
}

pub struct WorkersPanel {
    deps: PaneDeps,
    orchestration: Option<Entity<Orchestration>>,
    /// "Hold isolated changes for review", in the ⋯ menu.
    tools: crate::panes::Tools,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl WorkersPanel {
    pub fn new(deps: PaneDeps, orchestration: Option<Entity<Orchestration>>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(orchestration) = &orchestration {
            subscriptions.push(cx.observe(orchestration, |_, _, cx| cx.notify()));
            let session = orchestration.read(cx).session().clone();
            subscriptions.push(cx.observe(&session, |_, _, cx| cx.notify()));
        }
        Self {
            deps,
            tools: super::tools(orchestration.as_ref()),
            orchestration,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn tools(&self) -> &crate::panes::Tools {
        &self.tools
    }

    fn open_worker(&self, name: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.orchestration.as_ref().map(|orchestration| orchestration.read(cx).session().clone()) else {
            return;
        };
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, Some(name), window, cx));
        });
    }

    /// The cards in list order.
    fn cards(&self, orchestration: &Orchestration, session: &AgentSession, t: &Tokens, cx: &App) -> Vec<Card> {
        let subagents = session.subagents();
        let task_branch = crate::tasks::branch::of(orchestration.session(), cx).map(|branch| branch.branch);
        let order = model::list_order(subagents, |id| session.subagent_span(id).map(|(start, _)| start));
        order
            .into_iter()
            .map(|ix| {
                let agent = &subagents[ix];
                let phase = model::phase(agent);
                let (reads, edits) = match session.worker_session(&agent.name) {
                    Some(worker) => {
                        let work = worker.read(cx).work();
                        (Some(work.reads().len()), work.files().len())
                    }
                    None => (None, edited_files(session, &agent.name)),
                };
                let held = orchestration.held_of(&agent.name);
                let pill = match (held, phase, model::waits_on(agent)) {
                    (Some(held), _, _) if held.clean => (SharedString::new_static("ready to merge"), t.warning),
                    (Some(_), _, _) => (SharedString::new_static("conflicts"), t.danger),
                    (None, Phase::Waiting, Some(on)) => (format!("waits on {on}").into(), t.text_muted),
                    (None, Phase::Working, _) => (SharedString::new_static(activity_word(agent)), t.accent),
                    (None, phase, _) => (SharedString::new_static(phase.label()), phase_color(phase, t)),
                };
                let cost = agent.usage.cost_usd.map(format_cost);
                let footer = match phase {
                    Phase::Waiting => match model::waits_on(agent) {
                        Some(on) => format!("blocked by {on}"),
                        None => "waiting on other agents".into(),
                    },
                    Phase::Interrupted => "interrupted · resumes with its lead".into(),
                    Phase::Failed => match &agent.status {
                        dove_agents::Status::Failed(reason) => model::first_line(reason).to_string(),
                        _ => "failed".into(),
                    },
                    _ => {
                        let mut parts = Vec::new();
                        if let Some(reads) = reads {
                            parts.push(format!("{} read", files_label(reads)));
                        }
                        parts.push(format!("{edits} edited"));
                        if let Some(cost) = cost {
                            parts.push(cost);
                        }
                        parts.join(" · ")
                    }
                };
                Card {
                    name: agent.name.as_str().into(),
                    phase,
                    task: SharedString::from(model::first_line(&agent.task).to_string()),
                    pill,
                    place: place(&agent.name, orchestration.is_isolated(&agent.name), agent.isolated, task_branch.as_deref()),
                    progress: model::progress(agent, session.board()),
                    footer: footer.into(),
                    span: session.subagent_span(&agent.id),
                }
            })
            .collect()
    }

    /// One worker card (`worker-queue`): avatar, name and pill; the task;
    /// its worktree; progress; files read and edited and cost.
    fn render_card(
        &self,
        card: &Card,
        height: Option<f32>,
        footer: bool,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = name_key(&card.name);
        let alert = matches!(card.phase, Phase::NeedsYou);
        let border = if alert { t.warning } else { t.border_strong };
        let name = card.name.clone();
        let (pill_label, pill_color) = card.pill.clone();
        let accent_border = t.accent_border;
        let branch = card.place.clone();
        v_flex()
            .id(("orchestration-card", key))
            .flex_none()
            .when_some(height, |card, height| card.h(px(height)).overflow_hidden())
            .gap(px(5.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(t.popover_bg)
            .map(|card| if alert { card.border_2() } else { card.border_1() })
            .border_color(border)
            .shadow(vec![BoxShadow {
                color: t.shadow.opacity(0.267),
                offset: point(px(0.), px(4.)),
                blur_radius: px(12.),
                spread_radius: px(0.),
                inset: false,
            }])
            .cursor_pointer()
            .hover(move |style| style.border_color(accent_border))
            .managed_tooltip(|window, cx| Tooltip::new("Watch this worker").build(window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_worker(name.clone(), window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(flock_logo(px(22.), t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(SharedString::from(card.name.to_string())),
                    )
                    .child(pill(pill_label, pill_color, t)),
            )
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(px(12.5))
                    .line_height(px(16.))
                    .text_color(t.text_secondary)
                    .child(card.task.clone()),
            )
            .child(h_flex().w_full().gap(px(6.)).child(Icon::new(branch.0).size(px(12.)).text_color(t.text_muted)).child(
                div().font_family(t.mono_font.clone()).text_size(px(11.)).line_height(px(14.)).text_color(t.text_muted).child(branch.1),
            ))
            .child(progress_bar(key, card.progress, phase_color(card.phase, t), t, window, cx))
            .when(footer, |this| {
                this.child(
                    div()
                        .w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .line_height(px(14.))
                        .text_color(t.line_number)
                        .child(card.footer.clone()),
                )
            })
    }

    fn render_list(&self, cards: &[Card], t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(10.))
            .children(cards.iter().map(|card| self.render_card(card, None, true, t, window, cx).w_full()).collect::<Vec<_>>())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_graph(
        &self,
        cards: &[Card],
        info: &GraphInfo,
        width: f32,
        min_height: f32,
        t: &Tokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let heights: Vec<f32> = cards.iter().map(|card| if card.phase.running() { CARD_H } else { CARD_H_DONE }).collect();
        let layout = model::graph_layout(&heights, width, min_height);
        let mid = |(x, y): (f32, f32), h: f32| (x, y + h / 2.);
        let plan_out = mid((layout.plan.0 + NODE_W, layout.plan.1), NODE_H);
        let judge_in = mid(layout.judge, NODE_H);
        let judge_out = (layout.judge.0 + NODE_W, judge_in.1);
        let merge_in = mid(layout.merge, NODE_H);
        let merge_out = (layout.merge.0 + NODE_W, merge_in.1);
        let mut edges: Vec<Edge> = Vec::new();
        for (card, (pos, height)) in cards.iter().zip(layout.cards.iter().zip(&heights)) {
            let left = mid(*pos, *height);
            let right = (pos.0 + CARD_W, left.1);
            edges.push(Edge { from: plan_out, to: left, color: t.border_strong, dashed: false });
            let (color, dashed) = match card.phase {
                Phase::Working | Phase::Tests | Phase::NeedsYou => (t.accent.opacity(0.533), false),
                Phase::Done => (t.status_done.opacity(0.667), false),
                Phase::Failed => (t.danger.opacity(0.5), true),
                Phase::Waiting | Phase::Starting | Phase::Interrupted => (t.border_strong, true),
            };
            edges.push(Edge { from: right, to: judge_in, color, dashed });
        }
        edges.push(Edge { from: judge_out, to: merge_in, color: t.border_strong, dashed: false });
        edges.push(Edge { from: merge_out, to: (merge_out.0 + 40., merge_out.1), color: t.border_strong, dashed: false });

        let GraphInfo { plan_sub, judge_sub, judge_color, merge_sub, merge_color } = info.clone();

        let canvas_edges = edges;
        let mut graph = div()
            .relative()
            .w(px(width))
            .h(px(layout.height))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        for edge in &canvas_edges {
                            paint_edge(window, bounds.origin, edge);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(node("orchestration-plan", layout.plan, IconName::ListChecks, "Plan".into(), plan_sub, None, t))
            .child(node("orchestration-judge", layout.judge, IconName::ShieldCheck, "Judge".into(), judge_sub, judge_color, t))
            .child(node("orchestration-merge", layout.merge, IconName::GitMerge, "Merge".into(), merge_sub, merge_color, t));
        for ((card, pos), height) in cards.iter().zip(&layout.cards).zip(&heights) {
            let footer = card.phase.running();
            graph = graph.child(
                self.render_card(card, Some(*height), footer, t, window, cx).absolute().left(px(pos.0)).top(px(pos.1)).w(px(CARD_W)),
            );
        }
        graph
    }

    fn render_timeline(&self, cards: &[Card], t: &Tokens, cx: &mut Context<Self>) -> Div {
        let now = Instant::now();
        let spans: Vec<(Instant, Option<Instant>)> = cards.iter().map(|card| card.span.unwrap_or((now, None))).collect();
        let timeline = model::timeline(&spans, now);
        let running = cards.iter().any(|card| card.phase.running());
        let grid = t.border;
        let ticks = timeline.ticks.clone();
        let axis = h_flex().w_full().h(px(22.)).child(div().flex_none().w(px(NAME_W))).child(div().flex_1().h_full().relative().children(
            ticks.iter().map(|(at, tick)| {
                div()
                    .absolute()
                    .left(relative(*at))
                    .top(px(3.))
                    .ml(px(if *at > 0.97 { -26. } else { 3. }))
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.text_muted)
                    .child(SharedString::from(model::tick_label(*tick)))
            }),
        ));
        let rows = cards.iter().zip(&timeline.bars).zip(&spans).map(|((card, (start, end)), (from, to))| {
            let color = phase_color(card.phase, t);
            let name = card.name.clone();
            let hover = t.hover_bg;
            let elapsed = model::span_label(to.unwrap_or(now).saturating_duration_since(*from));
            let width = (end - start).max(0.004);
            h_flex()
                .id(("orchestration-span", name_key(&card.name)))
                .w_full()
                .h(px(30.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_worker(name.clone(), window, cx)))
                .child(
                    h_flex().flex_none().w(px(NAME_W)).gap(px(7.)).pl(px(6.)).child(flock_logo(px(16.), t)).child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(SharedString::from(card.name.to_string())),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .relative()
                        .children(ticks.iter().map(|(at, _)| div().absolute().left(relative(*at)).top_0().bottom_0().w(px(1.)).bg(grid)))
                        .child(
                            h_flex()
                                .absolute()
                                .left(relative(*start))
                                .w(relative(width))
                                .min_w(px(4.))
                                .top(px(9.))
                                .h(px(12.))
                                .rounded(px(6.))
                                .bg(color.opacity(if card.phase.running() { 0.85 } else { 0.55 }))
                                .when(*end > 0.25, |bar| {
                                    bar.px(px(6.)).child(
                                        div()
                                            .font_family(t.mono_font.clone())
                                            .text_size(px(10.))
                                            .text_color(t.on_primary)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(SharedString::from(elapsed)),
                                    )
                                }),
                        ),
                )
        });
        let now_line = running.then(|| div().absolute().top_0().bottom_0().right(px(0.)).w(px(1.5)).bg(t.accent.opacity(0.7)));
        let total = format_spaced_elapsed(timeline.total);
        v_flex()
            .w_full()
            .p(px(10.))
            .gap(px(2.))
            .child(axis)
            .child(
                v_flex()
                    .w_full()
                    .relative()
                    .gap(px(2.))
                    .children(rows.collect::<Vec<_>>())
                    .child(h_flex().absolute().top_0().bottom_0().left(px(NAME_W)).right_0().children(now_line)),
            )
            .child(
                div()
                    .pt(px(6.))
                    .pl(px(NAME_W))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(if running { format!("{total} so far") } else { format!("{total} in all") })),
            )
    }

    /// The header's segmented control: Graph, List, Timeline.
    fn render_segments(&self, view: WorkerView, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let segments = [(WorkerView::Graph, "Graph"), (WorkerView::List, "List"), (WorkerView::Timeline, "Timeline")];
        let entity = cx.entity_id().as_u64();
        h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(8.)).bg(t.well_bg).children(segments.into_iter().enumerate().map(
            |(ix, (target, label))| {
                let on = ease(
                    ease_id("orchestration-segment", entity * 4 + ix as u64),
                    if view == target { 1. } else { 0. },
                    SELECT_EASE,
                    window,
                    cx,
                );
                let hover = t.text;
                h_flex()
                    .id(("orchestration-segment", ix))
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(t.hover_bg.opacity(on))
                    .text_size(px(12.))
                    .text_color(mix(t.text_muted, t.text, on))
                    .cursor_pointer()
                    .hover(move |style| style.text_color(hover))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(orchestration) = &this.orchestration {
                            orchestration.update(cx, |orchestration, cx| orchestration.set_view(target, cx));
                        }
                    }))
            },
        ))
    }
}

/// What the graph's Plan, Judge and Merge nodes say.
#[derive(Clone)]
struct GraphInfo {
    plan_sub: SharedString,
    judge_sub: SharedString,
    /// A running or finished reviewer's colour.
    judge_color: Option<Hsla>,
    merge_sub: SharedString,
    /// Amber while changes wait for review.
    merge_color: Option<Hsla>,
}

/// Plan: "<lead> · lead"; Judge: the reviewer role's model; Merge: the
/// branch changes land on, or how many wait for review.
fn graph_info(orchestration: &Orchestration, session: &AgentSession, task_branch: Option<&str>, t: &Tokens) -> GraphInfo {
    let reviewer = session.subagents().iter().find(|agent| agent.agent.as_deref() == Some("reviewer"));
    let held = orchestration.held().len();
    GraphInfo {
        plan_sub: format!("{} · lead", session.info().name).into(),
        judge_sub: orchestration.judge().cloned().unwrap_or_else(|| SharedString::new_static("reviewer")),
        judge_color: reviewer.map(|agent| phase_color(model::phase(agent), t)),
        merge_sub: match (held, task_branch.or_else(|| orchestration.branch().map(SharedString::as_ref))) {
            (0, Some(branch)) => format!("into {branch}").into(),
            (0, None) => SharedString::new_static("into your tree"),
            (1, _) => SharedString::new_static("1 change to review"),
            (n, _) => format!("{n} changes to review").into(),
        },
        merge_color: (held > 0).then_some(t.warning),
    }
}

/// A worker's file changes when its transcript isn't loaded: the
/// distinct files its forwarded edits touched.
fn edited_files(session: &AgentSession, name: &str) -> usize {
    let mut paths: Vec<&std::path::Path> = session
        .worker_edits()
        .iter()
        .filter(|edit| &*edit.agent == name)
        .flat_map(|edit| edit.call.locations.iter().map(|path| path.as_path()))
        .collect();
    paths.sort();
    paths.dedup();
    paths.len()
}

/// Where worker `name` works, for its card: the branch of its copy while
/// the copy is there, "in its own copy" once a copy it had is gone (merged,
/// discarded or stopped), the lead's task branch when the task runs on one,
/// else the user's tree.
fn place(name: &str, has_copy: bool, isolated: bool, task_branch: Option<&str>) -> (IconName, SharedString) {
    if has_copy {
        (IconName::GitBranch, format!("w/{name}").into())
    } else if isolated {
        (IconName::GitBranch, SharedString::new_static("in its own copy"))
    } else if let Some(branch) = task_branch {
        (IconName::GitBranch, SharedString::from(branch.to_owned()))
    } else {
        (IconName::Folder, SharedString::new_static("in your tree"))
    }
}

/// The pill word of a working agent, from its latest tool call.
fn activity_word(agent: &Subagent) -> &'static str {
    let activity = agent.activity.as_deref().map(model::first_line).unwrap_or_default();
    let name = activity.split(": ").next().unwrap_or_default().trim();
    if activity.starts_with("$ ") {
        return "running";
    }
    match name {
        "edit" | "multi_edit" | "apply_patch" | "write" | "delete" | "move" => "editing",
        "read" | "ls" | "search" | "files" | "grep" | "glob" | "find" => "reading",
        "web_search" | "fetch" | "web_fetch" | "web" => "fetching",
        "message" | "answer" | "handoff" => "talking",
        "yield" => "reporting",
        "plan" => "planning",
        "task" => "delegating",
        _ => "working",
    }
}

/// A number for a worker's element ids and transitions.
fn name_key(name: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

/// A status pill (`pill`): a dot and a word in `color`, on its tint.
fn pill(label: SharedString, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(t.chip_size).whitespace_nowrap().text_color(color).child(label))
}

/// The 4px progress bar (`prog`): eased to a fraction, or a sweep while
/// the worker is busy with nothing to measure.
fn progress_bar(key: u64, progress: Progress, color: Hsla, t: &Tokens, window: &mut Window, cx: &mut App) -> AnyElement {
    let track = div().relative().w_full().h(px(4.)).rounded(px(2.)).bg(t.border).overflow_hidden();
    match progress {
        Progress::Fraction(fraction) => {
            let shown = ease(ease_id("orchestration-progress", key), fraction.clamp(0., 1.), SELECT_EASE * 2, window, cx);
            track.child(div().absolute().left_0().top_0().h_full().w(relative(shown)).rounded(px(2.)).bg(color)).into_any_element()
        }
        Progress::Busy => {
            let cycle = motion::duration(SWEEP, cx);
            let bar = div().absolute().top_0().h_full().w(relative(0.3)).rounded(px(2.)).bg(color);
            if cycle.is_zero() {
                return track.child(bar.left_0()).into_any_element();
            }
            track
                .child(bar.with_animation(
                    ElementId::NamedInteger("orchestration-sweep".into(), key),
                    Animation::new(cycle).repeat(),
                    |bar, t| bar.left(relative(t * 1.3 - 0.3)),
                ))
                .into_any_element()
        }
    }
}

/// A graph node (`node-plan`): an icon, a name and a muted line; its
/// border takes `ring` (a running reviewer, held changes).
fn node(
    id: &'static str,
    at: (f32, f32),
    icon: IconName,
    name: SharedString,
    sub: SharedString,
    ring: Option<Hsla>,
    t: &Tokens,
) -> Stateful<Div> {
    v_flex()
        .id(id)
        .absolute()
        .left(px(at.0))
        .top(px(at.1))
        .w(px(NODE_W))
        .h(px(NODE_H))
        .gap(px(4.))
        .items_center()
        .justify_center()
        .rounded(px(12.))
        .bg(t.popover_bg)
        .border_1()
        .border_color(ring.unwrap_or(t.border_strong))
        .child(Icon::new(icon).size(px(16.)).text_color(t.text_secondary))
        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
        .child(
            div()
                .max_w(px(NODE_W - 12.))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_size(px(10.5))
                .text_color(ring.unwrap_or(t.text_muted))
                .child(sub),
        )
}

/// One wire of the graph, in the graph's own coordinates.
struct Edge {
    from: (f32, f32),
    to: (f32, f32),
    color: Hsla,
    dashed: bool,
}

/// Paint `edge` as the frame's wires: an S-curve between the two ends
/// (a straight line when they are level), 1.5px.
fn paint_edge(window: &mut Window, origin: Point<Pixels>, edge: &Edge) {
    let at = |(x, y): (f32, f32)| point(origin.x + px(x), origin.y + px(y));
    let mut path = PathBuilder::stroke(px(1.5));
    if edge.dashed {
        path = path.dash_array(&[px(4.), px(4.)]);
    }
    path.move_to(at(edge.from));
    if (edge.from.1 - edge.to.1).abs() < 0.5 {
        path.line_to(at(edge.to));
    } else {
        let bend = (edge.to.0 - edge.from.0) / 2.;
        path.cubic_bezier_to(at(edge.to), at((edge.from.0 + bend, edge.from.1)), at((edge.to.0 - bend, edge.to.1)));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, edge.color);
    }
}

impl EventEmitter<PanelEvent> for WorkersPanel {}

impl Focusable for WorkersPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for WorkersPanel {
    fn panel_name(&self) -> &'static str {
        WORKERS_PANEL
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
        PanelState::new(WORKERS_PANEL)
    }
}

impl Panel for WorkersPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(SharedString::new_static("Workers"))
    }

    /// "Workers · 4 running in parallel · 1 done".
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let meta = self.orchestration.as_ref().map(|orchestration| {
            let subagents = orchestration.read(cx).session().read(cx).subagents();
            SharedString::from(model::tally(subagents).header())
        });
        header_title(IconName::Workflow, "Workers", meta, &t)
    }

    fn title_suffix(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let view = self.orchestration.as_ref()?.read(cx).view();
        let t = tokens(cx);
        Some(self.render_segments(view, &t, window, cx))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for WorkersPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let root =
            div().id("orchestration-workers").track_focus(&self.focus_handle).size_full().font_family(t.ui_font.clone()).text_color(t.text);
        let Some(orchestration) = self.orchestration.clone() else {
            return root;
        };
        let (cards, info, view) = {
            let orchestration = orchestration.read(cx);
            let session = orchestration.session().read(cx);
            let task_branch = crate::tasks::branch::of(orchestration.session(), cx).map(|branch| branch.branch);
            (
                self.cards(orchestration, session, &t, cx),
                graph_info(orchestration, session, task_branch.as_deref(), &t),
                orchestration.view(),
            )
        };
        if cards.is_empty() {
            // Its lead changing files or running commands itself.
            let alone = {
                let session = orchestration.read(cx).session().read(cx);
                !session.work().files().is_empty() || crate::tasks::works_alone(session.items())
            };
            let text = if alone {
                "The lead is doing this itself: no workers."
            } else {
                "No workers yet: they show here once the lead splits the work."
            };
            return root.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(Icon::new(IconName::Workflow).size(px(22.)).text_color(t.line_number))
                    .child(div().text_size(px(12.5)).text_color(t.text_muted).child(text)),
            );
        }
        let bounds = self.scroll.bounds();
        let width = f32::from(bounds.size.width).max(CARDS_MIN_W);
        let height = f32::from(bounds.size.height).max(0.);
        let body = match view {
            WorkerView::List => self.render_list(&cards, &t, window, cx),
            WorkerView::Graph => self.render_graph(&cards, &info, width, height, &t, window, cx),
            WorkerView::Timeline => self.render_timeline(&cards, &t, cx),
        };
        let fade = motion::duration(VIEW_EASE, cx);
        let body = if fade.is_zero() {
            body.into_any_element()
        } else {
            body.with_animation(ElementId::NamedInteger("orchestration-view".into(), view as u64), Animation::new(fade), |body, t| {
                body.opacity(t)
            })
            .into_any_element()
        };
        root.child(
            div()
                .id("orchestration-workers-scroll")
                .size_full()
                .overflow_y_scroll()
                .when(view == WorkerView::Graph, |this| this.overflow_x_scroll())
                .track_scroll(&self.scroll)
                .child(body),
        )
    }
}

/// The graph's width at least, so a narrow block scrolls sideways.
const CARDS_MIN_W: f32 = 880.;

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test`; this is a plain test.
    use std::prelude::rust_2024::test;

    #[test]
    fn an_isolated_worker_is_never_in_your_tree() {
        assert_eq!(place("Scout", true, true, None).1.as_ref(), "w/Scout");
        // Its copy is gone once it stopped or merged: still not the tree.
        assert_eq!(place("Scout", false, true, None).1.as_ref(), "in its own copy");
        assert_eq!(place("Scout", false, false, Some("task/build-bodycam")).1.as_ref(), "task/build-bodycam");
        assert_eq!(place("Scout", false, false, None).1.as_ref(), "in your tree");
    }
}
