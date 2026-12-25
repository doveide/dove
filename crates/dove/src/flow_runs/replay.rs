//! Replaying a run (frame 153489, sheet 154744): nothing runs again; the
//! flow is drawn as it ran, at a moment of the run. On the left, what
//! happened (each moment; click one to go there) and the cost by step; in
//! the middle the graph with each node's state at that moment, the wires
//! that just carried something lit with what, a loop's wire red with its
//! reason, and the player (play / pause at 1×, 2× or 4×, skipping time
//! nobody worked; the previous and next moment; jump to the failure; the
//! track to scrub). On the right, the moment: an exchange between agents in
//! full, or a step's model, time, tokens, cost, what it got and gave back;
//! Copy conversation and Run again from here. Click a node or a wire on the
//! graph for the same in a popover.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dove_flow::runs::{self, Ev, Mark, Moment, MomentKind, RunRecord, StepKind};
use dove_flow::{Flow, NodeKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{model_name, node_hue};
use crate::{
    flow_editor::{
        canvas::{CanvasEvent, FlowCanvas, NodeRun, RunOverlay},
        doc::FlowDoc,
    },
    kit::{Btn, Segmented, dot},
    theme::{Tokens, tokens, with_alpha},
};

/// How often the player moves while it plays.
const TICK: Duration = Duration::from_millis(100);
/// A gap longer than this with nobody working is skipped while playing.
const SKIP_OVER_MS: u64 = 3_000;

#[derive(Clone, Debug)]
pub enum ReplayEvent {
    /// Run again from here: the step of the moment.
    RunAgain { run: Arc<RunRecord>, node: String },
}

/// What a click on the graph opened.
#[derive(Clone, Debug)]
enum Popover {
    Node { node: String, at: Point<Pixels> },
    Wire { wire: String, at: Point<Pixels>, full: bool },
}

pub struct Replay {
    me: WeakEntity<Self>,
    run: Arc<RunRecord>,
    flow: Option<Arc<Flow>>,
    moments: Vec<Moment>,
    canvas: Option<Entity<FlowCanvas>>,
    /// The moment shown (ms into the run) and the moment selected in the list.
    at: u64,
    selected: usize,
    playing: bool,
    speed: u64,
    popover: Option<Popover>,
    track: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    _player: Option<Task<()>>,
    _canvas_events: Option<Subscription>,
}

impl EventEmitter<ReplayEvent> for Replay {}

impl Replay {
    pub fn new(run: Arc<RunRecord>, cx: &mut Context<Self>) -> Self {
        let flow = run.flow().map(Arc::new);
        let moments = run.moments();
        let (canvas, events) = match &flow {
            Some(flow) => {
                let doc = cx.new(|_| FlowDoc::new((**flow).clone(), None));
                // Its play bar takes the legend's and the zoom's place (153489).
                let canvas = cx.new(|cx| {
                    let mut canvas = FlowCanvas::run_view(doc, cx);
                    canvas.set_replaying(true, cx);
                    canvas
                });
                let events = cx.subscribe(&canvas, |this: &mut Self, _, event: &CanvasEvent, cx| {
                    match event {
                        CanvasEvent::RunNode { node, screen } => this.popover = Some(Popover::Node { node: node.to_string(), at: *screen }),
                        CanvasEvent::RunWire { wire, screen } => {
                            this.popover = Some(Popover::Wire { wire: wire.to_string(), at: *screen, full: false })
                        }
                        _ => return,
                    }
                    cx.notify();
                });
                (Some(canvas), Some(events))
            }
            None => (None, None),
        };
        // It opens at the failure, else at the start.
        let selected = moments.iter().position(|moment| moment.kind == MomentKind::Failed).unwrap_or(0);
        let mut this = Self {
            me: cx.weak_entity(),
            at: moments.get(selected).map_or(0, |moment| moment.t),
            run,
            flow,
            moments,
            canvas,
            selected,
            playing: false,
            speed: 2,
            popover: None,
            track: std::rc::Rc::default(),
            _player: None,
            _canvas_events: events,
        };
        this.sync(cx);
        this
    }

    fn end(&self) -> u64 {
        self.run.took_ms().max(1)
    }

    /// Draw the graph as it was at `self.at`.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if let Some(canvas) = self.canvas.clone() {
            let overlay = overlay_at(&self.run, self.flow.as_deref(), self.at);
            canvas.update(cx, |canvas, cx| canvas.set_run(overlay, cx));
        }
        cx.notify();
    }

    fn go(&mut self, at: u64, cx: &mut Context<Self>) {
        self.at = at.min(self.end());
        self.selected = self.moments.iter().rposition(|moment| moment.t <= self.at).unwrap_or(0);
        self.popover = None;
        self.sync(cx);
    }

    fn go_moment(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(moment) = self.moments.get(ix) else { return };
        self.at = moment.t;
        self.selected = ix;
        self.popover = None;
        self.sync(cx);
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.playing = !self.playing;
        if !self.playing {
            self._player = None;
            cx.notify();
            return;
        }
        if self.at >= self.end() {
            self.at = 0;
        }
        self._player = Some(cx.spawn(async move |this, cx| {
            let mut last = Instant::now();
            loop {
                cx.background_executor().timer(TICK).await;
                let elapsed = last.elapsed();
                last = Instant::now();
                let go_on = this
                    .update(cx, |this, cx| {
                        let mut next = this.at + elapsed.as_millis() as u64 * this.speed;
                        // Skip time nobody worked: on to just before the next moment.
                        if let Some(moment) = this.moments.iter().find(|moment| moment.t > this.at)
                            && moment.t.saturating_sub(this.at) > SKIP_OVER_MS
                            && !busy(&this.run, this.at)
                        {
                            next = next.max(moment.t.saturating_sub(500));
                        }
                        let end = this.end();
                        this.go(next, cx);
                        if next >= end {
                            this.playing = false;
                            cx.notify();
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !go_on {
                    return;
                }
            }
        }));
        cx.notify();
    }

    pub fn header_title(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let (ended, _) = self.run.ended_text(false);
        v_flex()
            .min_w_0()
            .gap(px(1.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(14.)).text_color(t.text_secondary).child(self.run.head.flow_name.clone()))
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(format!("Run #{}", self.run.head.number)),
                    ),
            )
            .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!(
                "{} · {} · {}",
                self.run.head.asked,
                super::when(self.run.head.started_at),
                lower_first(ended.split(" · ").next().unwrap_or(""))
            )))
            .into_any_element()
    }

    pub fn header_right(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(10.))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Replay · nothing runs"))
            .child(
                div()
                    .py(px(3.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.surface_subtle)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .child(format!("{} this run", runs::money(self.run.cost()))),
            )
            .into_any_element()
    }

    fn render_log(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let flow = self.flow.as_deref();
        let events = v_flex().id("replay-log").flex_1().min_h_0().w_full().gap(px(1.)).py(px(8.)).px(px(6.)).overflow_y_scroll().children(
            self.moments.iter().enumerate().map(|(ix, moment)| {
                let selected = ix == self.selected;
                let future = moment.t > self.at;
                let (icon, color) = moment_icon(moment, flow, t);
                h_flex()
                    .id(("replay-moment", ix))
                    .w_full()
                    .items_start()
                    .gap(px(8.))
                    .py(px(6.))
                    .px(px(10.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(with_alpha(t.blue, 0x29)))
                    .when(future && !selected, |this| this.opacity(0.5))
                    .when(!selected, |this| this.hover(|this| this.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.go_moment(ix, cx)))
                    .child(
                        div()
                            .w(px(32.))
                            .flex_none()
                            .text_size(px(11.))
                            .font_family(crate::theme::MONO_FONT)
                            .text_color(if selected { t.text } else { t.text_muted })
                            .child(runs::clock(moment.t)),
                    )
                    .child(div().pt(px(1.)).child(Icon::new(icon).size(px(13.)).text_color(color)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                                    .text_color(t.text)
                                    .child(moment.title.clone()),
                            )
                            .children(moment.sub.clone().map(|sub| {
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(11.))
                                    .line_height(px(15.))
                                    .text_color(if moment.tone == runs::Tone::Bad { t.red } else { t.text_muted })
                                    .child(sub)
                            })),
                    )
            }),
        );
        let costs = self.run.cost_by_step();
        let total = self.run.cost();
        let cost = v_flex()
            .w_full()
            .gap(px(5.))
            .pt(px(10.))
            .px(px(14.))
            .pb(px(12.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Cost by step"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(runs::money(total))),
            )
            .children(costs.into_iter().map(|(node, name, usd)| {
                let hue = node_hue(flow, &node, t);
                let share = if total > 0. { (usd / total).clamp(0., 1.) as f32 } else { 0. };
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .child(dot(hue).size(px(7.)))
                    .child(div().w(px(62.)).flex_none().truncate().text_size(px(11.5)).text_color(t.text).child(name))
                    .child(
                        div()
                            .w(px(84.))
                            .h(px(4.))
                            .flex_none()
                            .rounded(px(2.))
                            .bg(t.surface_active)
                            .child(div().h_full().w(px(84. * share)).rounded(px(2.)).bg(hue)),
                    )
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(runs::money(usd)))
            }));
        v_flex()
            .w(px(260.))
            .h_full()
            .flex_none()
            .bg(t.chrome_bg)
            .child(
                h_flex()
                    .w_full()
                    .h(px(44.))
                    .flex_none()
                    .gap(px(8.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("What happened"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{} events", self.moments.len()))),
            )
            .child(events)
            .child(cost)
    }

    fn render_player(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let end = self.end();
        let failure = self.moments.iter().position(|moment| moment.kind == MomentKind::Failed);
        let speeds = [1u64, 2, 4];
        let selected = speeds.iter().position(|speed| *speed == self.speed);
        let me = self.me.clone();
        let speed = speeds
            .iter()
            .fold(Segmented::new("replay-speed").selected(selected), |seg, speed| seg.item_with(format!("{speed}×"), None, None, None))
            .on_select(move |ix, _, cx| {
                let _ = me.update(cx, |this, cx| {
                    this.speed = speeds[ix];
                    cx.notify();
                });
            });
        let segments = segments(&self.run);
        let flow = self.flow.as_deref();
        let at = self.at;
        let x_of = |t_ms: u64| (t_ms as f32 / end as f32).clamp(0., 1.);
        let markers: Vec<(f32, IconName, Hsla)> = self
            .moments
            .iter()
            .filter_map(|moment| match moment.kind {
                MomentKind::Asked => Some((x_of(moment.t), IconName::Reply, if moment.t <= at { t.text } else { t.text_muted })),
                MomentKind::Decided if moment.tone == runs::Tone::Bad => Some((x_of(moment.t), IconName::X, t.red)),
                MomentKind::Failed | MomentKind::Paused => Some((x_of(moment.t), IconName::TriangleAlert, t.red)),
                MomentKind::AskedYou => Some((x_of(moment.t), IconName::Eye, t.yellow)),
                _ => None,
            })
            .collect();
        let track_bounds = self.track.clone();
        let track = div()
            .id("replay-track")
            .relative()
            .w_full()
            .h(px(40.))
            .cursor_pointer()
            .child(canvas(move |bounds, _, _| track_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .children(segments.into_iter().map(|(node, from, to)| {
                let hue = node_hue(flow, &node, t);
                let played = from <= at;
                div()
                    .absolute()
                    .top(px(18.))
                    .h(px(10.))
                    .left(relative(x_of(from)))
                    .w(relative((x_of(to) - x_of(from)).max(0.002)))
                    .rounded(px(2.))
                    .bg(with_alpha(hue, if played { 0xe6 } else { 0x59 }))
            }))
            .children(markers.into_iter().map(|(x, icon, color)| {
                div()
                    .absolute()
                    .top_0()
                    .left(relative(x))
                    .ml(px(-7.))
                    .size(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(13.)).text_color(color))
            }))
            .child(div().absolute().top(px(12.)).left(relative(x_of(at))).ml(px(-1.)).w(px(2.)).h(px(24.)).rounded(px(1.)).bg(t.text))
            .child(
                div()
                    .absolute()
                    .top(px(30.))
                    .left(relative(x_of(at)))
                    .ml(px(-6.))
                    .size(px(12.))
                    .rounded(px(6.))
                    .bg(t.text)
                    .shadow(vec![t.drop_shadow(2., 4., 0x80)]),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let bounds = this.track.get();
                    let width = f32::from(bounds.size.width).max(1.);
                    let x = (f32::from(event.position.x - bounds.origin.x) / width).clamp(0., 1.);
                    let end = this.end();
                    this.go((x * end as f32) as u64, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let bounds = this.track.get();
                let width = f32::from(bounds.size.width).max(1.);
                let x = (f32::from(event.position.x - bounds.origin.x) / width).clamp(0., 1.);
                let end = this.end();
                this.go((x * end as f32) as u64, cx);
            }));
        let icon_button = |id: &'static str, icon: IconName| {
            div()
                .id(id)
                .size(px(22.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .child(Icon::new(icon).size(px(12.)).text_color(t.text_secondary))
        };
        let loop_note = self.loop_note();
        // The player floats over the graph: it keeps presses, drags and the
        // wheel from reaching the canvas underneath, which would pan it (#562).
        v_flex()
            .occlude()
            .w_full()
            .gap(px(8.))
            .pt(px(10.))
            .px(px(15.))
            .pb(px(12.))
            .rounded(px(10.))
            .bg(t.chrome_bg.opacity(0.96))
            .border_1()
            .border_color(t.border_default)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("replay-play")
                            .size(px(26.))
                            .rounded(px(13.))
                            .bg(t.text)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .child(
                                Icon::new(if self.playing { IconName::Pause } else { IconName::Play })
                                    .size(px(14.))
                                    .text_color(t.chrome_bg),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
                    )
                    .child(icon_button("replay-prev", IconName::ChevronLeft).on_click(cx.listener(|this, _, _, cx| {
                        let ix = this.moments.iter().rposition(|moment| moment.t < this.at).unwrap_or(0);
                        this.go_moment(ix, cx);
                    })))
                    .child(icon_button("replay-next", IconName::ChevronRight).on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ix) = this.moments.iter().position(|moment| moment.t > this.at) {
                            this.go_moment(ix, cx);
                        }
                    })))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .font_family(crate::theme::MONO_FONT)
                            .text_color(t.text)
                            .child(runs::clock(self.at)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_family(crate::theme::MONO_FONT)
                            .text_color(t.text_muted)
                            .child(format!("/ {}", runs::clock(end))),
                    )
                    .child(speed)
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(loop_note.unwrap_or_else(|| "Skips waiting time".to_owned())),
                    )
                    .child(div().flex_1())
                    .when_some(failure, |this, ix| {
                        this.child(
                            h_flex()
                                .id("replay-jump-failure")
                                .gap(px(5.))
                                .py(px(2.))
                                .pl(px(7.))
                                .pr(px(8.))
                                .rounded(px(6.))
                                .bg(with_alpha(t.red, 0x1f))
                                .cursor_pointer()
                                .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                                .child(div().text_size(px(11.5)).text_color(t.red).child("Jump to the failure"))
                                .on_click(cx.listener(move |this, _, _, cx| this.go_moment(ix, cx))),
                        )
                    }),
            )
            .child(track)
    }

    /// "going back to Analyst, 1 of 2" while the replay is inside a loop.
    fn loop_note(&self) -> Option<String> {
        let moment = self.moments.get(self.selected)?;
        match moment.kind {
            MomentKind::Back => Some(format!(
                "going back to {}{}",
                moment.title.trim_start_matches("Back to "),
                moment.sub.as_ref().map(|sub| format!(", {}", sub.replace(" of at most ", " of "))).unwrap_or_default()
            )),
            _ => None,
        }
    }

    fn render_moment(&self, t: &Tokens) -> Div {
        let Some(moment) = self.moments.get(self.selected).cloned() else { return v_flex().w(px(320.)).h_full().bg(t.chrome_bg) };
        let flow = self.flow.as_deref();
        let names = self.run.names();
        let node = moment.node.clone();
        let (icon, color) = moment_icon(&moment, flow, t);
        let exchange = if moment.kind == MomentKind::Asked { self.run.exchange(moment.event) } else { Vec::new() };
        let question_of = (moment.kind == MomentKind::Asked).then(|| {
            let asked = self.moments.iter().filter(|other| other.kind == MomentKind::Asked && other.title == moment.title);
            let total = asked.clone().count();
            let nth = asked.take_while(|other| other.event <= moment.event).count();
            format!("question {nth} of {total}")
        });
        let title = match moment.kind {
            MomentKind::Asked => moment.title.replace(" asked ", " asks "),
            _ => moment.title.clone(),
        };
        let sub = [Some(format!("at {}", runs::clock(moment.t))), question_of].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let mut body = v_flex().id("replay-moment-body").flex_1().min_h_0().w_full().overflow_y_scroll();
        if !exchange.is_empty() {
            body = body.child(v_flex().w_full().gap(px(12.)).py(px(12.)).px(px(14.)).children(exchange.iter().map(|(at, agent, text)| {
                let node = self.run.node_of_agent(agent);
                let name = node.as_deref().map_or_else(|| agent.clone(), |node| self.run.name(&names, node));
                let model = node
                    .as_deref()
                    .and_then(|node| super::find(flow, node))
                    .and_then(|node| node.kind.agent())
                    .map(|agent| model_name(&agent.model))
                    .filter(|model| !model.is_empty());
                let cost = self.run.said_cost(agent, *at).map(message_cost);
                v_flex()
                    .w_full()
                    .gap(px(5.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(dot(node.as_deref().map_or(t.text_muted, |node| node_hue(flow, node, t))).size(px(7.)))
                            .child(div().text_size(px(11.5)).text_color(t.text).child(match model {
                                Some(model) => format!("{name} · {model}"),
                                None => name,
                            }))
                            .child(div().flex_1())
                            .children(cost.map(|cost| div().text_size(px(11.)).text_color(t.text_muted).child(cost))),
                    )
                    .children(text_blocks(text, t))
            })));
            if let Some(node) = &node {
                let had = self.run.inputs_by(node, moment.t);
                let earlier = self
                    .moments
                    .iter()
                    .filter(|other| other.kind == MomentKind::Asked && other.node == moment.node && other.event < moment.event)
                    .count();
                let name = self.run.name(&names, node);
                body = body.child(
                    v_flex()
                        .w_full()
                        .gap(px(6.))
                        .py(px(12.))
                        .px(px(14.))
                        .border_t_1()
                        .border_color(t.border_subtle)
                        .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(format!("What {name} had by now")))
                        .children(had.into_iter().map(|(port, from)| {
                            h_flex()
                                .gap(px(6.))
                                .child(dot(t.flow.pin_text).size(px(6.)))
                                .child(div().text_size(px(12.)).text_color(t.text).child(port))
                                .child(div().text_size(px(11.)).text_color(t.text_muted).child(from))
                        }))
                        .when(earlier > 0, |this| {
                            this.child(h_flex().gap(px(6.)).child(Icon::new(IconName::Reply).size(px(12.)).text_color(t.text_muted)).child(
                                div().text_size(px(12.)).text_color(t.text).child(if earlier == 1 {
                                    "1 earlier answer".to_owned()
                                } else {
                                    format!("{earlier} earlier answers")
                                }),
                            ))
                        }),
                );
            }
        } else if let Some(node) = &node {
            body = body.child(node_details(&self.run, flow, node, moment.t, t));
        } else if let Some(sub) = &moment.sub {
            body = body.child(div().p(px(14.)).text_size(px(12.)).text_color(t.text_secondary).child(sub.clone()));
        }
        let again_node = node.clone().or_else(|| self.run.at_node());
        let earlier: Vec<String> = again_node
            .as_deref()
            .map(|node| {
                runs::kept_before(&self.run, node)
                    .into_iter()
                    .filter(|step| step.kind == StepKind::Agent)
                    .map(|step| format!("{}'s", step.name))
                    .collect()
            })
            .unwrap_or_default();
        let try_line = match earlier.as_slice() {
            [] => "Try a change from this point.".to_owned(),
            done => format!("Try a change from this point without redoing {} work.", done.join(" and ")),
        };
        let copy_text =
            exchange.iter().map(|(at, agent, text)| format!("[{}] {agent}: {text}", runs::clock(*at))).collect::<Vec<_>>().join("\n\n");
        let me = self.me.clone();
        let run = self.run.clone();
        v_flex()
            .w(px(320.))
            .h_full()
            .flex_none()
            .bg(t.chrome_bg)
            .border_l_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .py(px(12.))
                    .px(px(14.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .rounded(px(8.))
                            .bg(t.surface_subtle)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(14.)).text_color(color)),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(1.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(sub)),
                    ),
            )
            .child(body)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .pt(px(12.))
                    .px(px(14.))
                    .pb(px(14.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(div().w_full().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(try_line))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .child(
                                Btn::new("replay-copy", "Copy conversation")
                                    .disabled(copy_text.is_empty())
                                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()))),
                            )
                            .child(div().flex_1())
                            .when_some(again_node, |this, node| {
                                this.child(Btn::new("replay-again", "Run again from here").primary().on_click(move |_, _, cx| {
                                    let (run, node) = (run.clone(), node.clone());
                                    let _ = me.update(cx, |_, cx| cx.emit(ReplayEvent::RunAgain { run, node }));
                                }))
                            }),
                    ),
            )
    }

    fn render_popover(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popover = self.popover.clone()?;
        let flow = self.flow.as_deref();
        let (at, card) = match popover {
            Popover::Node { node, at } => {
                let name = self.run.name(&self.run.names(), &node);
                let model =
                    super::find(flow, &node).and_then(|node| node.kind.agent()).map(|agent| model_name(&agent.model)).unwrap_or_default();
                let hue = node_hue(flow, &node, t);
                (
                    at,
                    v_flex()
                        .w(px(250.))
                        .rounded(px(9.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(6.))
                                .py(px(6.))
                                .px(px(10.))
                                .bg(with_alpha(hue, 0x4d))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child(format!("{name} in run #{}", self.run.head.number)),
                                )
                                .child(div().flex_1())
                                .child(div().text_size(px(11.)).text_color(t.text_secondary).child(model)),
                        )
                        .child(node_details(&self.run, flow, &node, self.at, t)),
                )
            }
            Popover::Wire { wire, at, full } => {
                let (when, label, text, files) = self.run.wire_at(&wire, self.at)?;
                let from = flow
                    .and_then(|flow| runs::wire_from(flow, &wire))
                    .map(|node| self.run.name(&self.run.names(), &node))
                    .unwrap_or_default();
                let to = flow
                    .and_then(|flow| runs::wire_to(flow, &wire))
                    .map(|node| self.run.name(&self.run.names(), &node))
                    .unwrap_or_default();
                let port = flow.and_then(|flow| runs::wire_port(flow, &wire)).unwrap_or_else(|| label.clone());
                let shown: String = if full { text.clone() } else { text.lines().take(8).collect::<Vec<_>>().join("\n") };
                let tokens = text.len() / 4;
                let copy = text.clone();
                (
                    at,
                    v_flex()
                        .w(px(236.))
                        .gap(px(6.))
                        .p(px(9.))
                        .rounded(px(9.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(6.))
                                .child(dot(t.flow.pin_text).size(px(6.)))
                                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(port))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(t.text_muted)
                                        .child(format!("{from} → {to} at {}", runs::clock(when))),
                                )
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .id("wire-copy")
                                        .cursor_pointer()
                                        .child(Icon::new(IconName::Copy).size(px(11.)).text_color(t.text_muted))
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                                ),
                        )
                        .child(
                            div()
                                .id("wire-text")
                                .w_full()
                                .max_h(px(if full { 320. } else { 140. }))
                                .overflow_y_scroll()
                                .p(px(7.))
                                .rounded(px(6.))
                                .bg(t.input_bg)
                                .text_size(px(10.5))
                                .line_height(px(14.))
                                .font_family(crate::theme::MONO_FONT)
                                .text_color(t.code_text)
                                .child(if shown.is_empty() {
                                    format!("{label}{}", if files.is_empty() { String::new() } else { format!(" · {}", files.join(", ")) })
                                } else {
                                    shown
                                }),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .child(div().text_size(px(10.5)).text_color(t.text_muted).child(format!(
                                    "{} · {}",
                                    runs::lines(&text),
                                    tokens_label(tokens)
                                )))
                                .child(div().flex_1())
                                .when(!full && text.lines().count() > 8, |this| {
                                    this.child(
                                        div()
                                            .id("wire-full")
                                            .text_size(px(10.5))
                                            .text_color(t.blue)
                                            .cursor_pointer()
                                            .child("Open in full")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(Popover::Wire { full, .. }) = &mut this.popover {
                                                    *full = true;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                }),
                        ),
                )
            }
        };
        Some(
            deferred(
                anchored().position(at + point(px(8.), px(8.))).snap_to_window().child(
                    div()
                        .occlude()
                        .shadow(vec![t.drop_shadow(10., 28., 0xa0)])
                        .rounded(px(9.))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.popover = None;
                            cx.notify();
                        }))
                        .child(card),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

impl Render for Replay {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let log = self.render_log(&t, cx);
        let player = self.render_player(&t, cx);
        let moment = self.render_moment(&t);
        let popover = self.render_popover(&t, cx);
        let centre = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(t.panel_bg)
            .children(self.canvas.clone())
            .when(self.canvas.is_none(), |this| {
                this.flex().items_center().justify_center().child(
                    div().text_size(px(12.)).text_color(t.text_muted).child("This run's flow can't be read, so its graph can't be drawn."),
                )
            })
            .child(div().absolute().left(px(14.)).right(px(14.)).bottom(px(35.)).child(player));
        h_flex().id("flow-replay").size_full().gap(px(1.)).bg(t.hairline).child(log).child(centre).child(moment).children(popover)
    }
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// "2.1K tokens".
fn tokens_label(tokens: usize) -> String {
    if tokens >= 1000 { format!("{:.1}K tokens", tokens as f32 / 1000.) } else { format!("{tokens} tokens") }
}

/// A message's text: prose as lines, ``` fences as code boxes.
fn text_blocks(text: &str, t: &Tokens) -> Vec<AnyElement> {
    text.split("```")
        .enumerate()
        .filter(|(_, part)| !part.trim().is_empty())
        .map(|(ix, part)| {
            if ix % 2 == 1 {
                let code = part
                    .split_once('\n')
                    .map_or(part, |(first, rest)| if first.trim().chars().all(char::is_alphanumeric) { rest } else { part });
                div()
                    .w_full()
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .font_family(crate::theme::MONO_FONT)
                    .text_color(t.code_text)
                    .child(code.trim_end().to_owned())
                    .into_any_element()
            } else {
                div().w_full().text_size(px(12.)).line_height(px(17.)).text_color(t.text).child(part.trim().to_owned()).into_any_element()
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
enum ReplayNodeStatus {
    Skipped { label: &'static str, reason: String },
    Ran(dove_flow::runs::Step),
    Message(String),
}

fn replay_node_status(run: &RunRecord, node: &str, at: u64) -> ReplayNodeStatus {
    let step = run.steps().into_iter().find(|step| step.node == node);
    let mark = run.frame(at).marks.get(node).cloned();
    let skip_text = |detail: Option<&str>| {
        detail
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "This step was skipped during this run.".to_owned())
    };
    if let Some((Mark::Skipped, detail)) = &mark {
        return ReplayNodeStatus::Skipped { label: "Skipped", reason: skip_text(detail.as_deref()) };
    }
    // `FlowRun::settle()` emits `Mark::Skipped` after `ReportToYou` / `WaitForAll`, so `T_skip` can
    // sit after the last clickable moment even when the node earlier entered `Queued` or `Waiting`.
    if matches!(mark, None | Some((Mark::Queued | Mark::Waiting, _)))
        && step.as_ref().is_none_or(|s| !matches!(s.mark, Mark::Done | Mark::Failed))
        && let Some((Mark::Skipped, detail)) = run.marks().get(node)
    {
        let last_moment_t = run.moments().last().map_or(0, |m| m.t);
        let label = if at >= last_moment_t { "Skipped" } else { "Skipped in this run" };
        return ReplayNodeStatus::Skipped { label, reason: skip_text(detail.as_deref()) };
    }
    if let Some(step) = step
        && step.from <= at
    {
        return ReplayNodeStatus::Ran(step);
    }
    let status = match mark {
        Some((_, Some(detail))) if !detail.trim().is_empty() => detail,
        Some((Mark::Done, _)) => "Completed.".to_owned(),
        Some((Mark::Waiting, _)) => "Waiting for upstream inputs.".to_owned(),
        _ => "Not reached yet at this moment.".to_owned(),
    };
    ReplayNodeStatus::Message(status)
}

/// A step's model, time, tokens and cost, what it got and gave back (sheet
/// 154744 "Click a node while replaying").
fn node_details(run: &RunRecord, flow: Option<&Flow>, node: &str, at: u64, t: &Tokens) -> Div {
    let cell = |label: &str, value: String| {
        v_flex()
            .gap(px(1.))
            .child(div().text_size(px(10.5)).text_color(t.text_muted).child(label.to_owned()))
            .child(div().text_size(px(11.5)).text_color(t.text).child(value))
    };
    let got = run.inputs_by(node, at);
    let gave = run
        .events
        .iter()
        .take_while(|stamped| stamped.t <= at)
        .filter_map(|stamped| match &stamped.ev {
            Ev::Wire { wire, text, .. }
                if !text.is_empty() && flow.and_then(|flow| runs::wire_from(flow, wire)).as_deref() == Some(node) =>
            {
                Some((flow.and_then(|flow| runs::wire_port(flow, wire)).unwrap_or_default(), text.clone()))
            }
            _ => None,
        })
        .last();
    let mut out = v_flex().w_full().gap(px(8.)).py(px(9.)).px(px(10.));
    match replay_node_status(run, node, at) {
        ReplayNodeStatus::Skipped { label, reason } => {
            out = out.child(
                v_flex()
                    .gap(px(3.))
                    .child(div().text_size(px(10.5)).text_color(t.text_muted).child(label))
                    .child(div().w_full().text_size(px(11.5)).line_height(px(15.)).text_color(t.text).child(reason)),
            );
        }
        ReplayNodeStatus::Ran(step) => {
            let time = format!(
                "{}{}",
                runs::took(step.to.saturating_sub(step.from), false),
                if step.runs > 1 { format!(" · ran {}", runs::times(step.runs)) } else { String::new() }
            );
            out = out.child(
                h_flex()
                    .w_full()
                    .gap(px(16.))
                    .child(cell("Time", time))
                    .when_some(step.tokens, |this, (input, output)| {
                        this.child(cell("Tokens", format!("{} in · {} out", short_count(input), short_count(output))))
                    })
                    .child(cell("Cost", runs::money(step.cost))),
            );
        }
        ReplayNodeStatus::Message(status) => {
            out = out.child(div().text_size(px(11.5)).line_height(px(15.)).text_color(t.text_muted).child(status));
        }
    }
    if !got.is_empty() {
        out = out.child(v_flex().gap(px(3.)).child(div().text_size(px(10.5)).text_color(t.text_muted).child("Got")).children(
            got.into_iter().map(|(port, from)| {
                h_flex()
                    .gap(px(6.))
                    .child(dot(t.flow.pin_text).size(px(5.)))
                    .child(div().text_size(px(11.)).text_color(t.text).child(format!("{port} · {from}")))
            }),
        ));
    }
    if let Some((port, text)) = gave {
        out = out.child(
            v_flex()
                .gap(px(3.))
                .child(div().text_size(px(10.5)).text_color(t.text_muted).child("Gave back"))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(dot(t.flow.pin_text).size(px(5.)))
                        .child(div().text_size(px(11.)).text_color(t.text).child(port)),
                )
                .child(
                    div()
                        .w_full()
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .text_color(t.text_muted)
                        .child(format!("“{}”", runs::excerpt(&text, 110))),
                ),
        );
    }
    out
}

/// "18.2K".
fn short_count(n: u64) -> String {
    if n >= 1000 { format!("{:.1}K", n as f64 / 1000.) } else { n.to_string() }
}

/// The icon of a moment in the log, and its colour.
fn moment_icon(moment: &Moment, flow: Option<&Flow>, t: &Tokens) -> (IconName, Hsla) {
    let node = moment.node.as_deref().and_then(|node| super::find(flow, node));
    let hue = moment.node.as_deref().map_or(t.text_secondary, |node| node_hue(flow, node, t));
    match moment.kind {
        MomentKind::Started => (IconName::Play, t.green),
        MomentKind::Asked | MomentKind::Said => (IconName::Reply, t.text_secondary),
        MomentKind::Decided => (IconName::GitFork, if moment.tone == runs::Tone::Bad { t.red } else { t.green }),
        MomentKind::Failed | MomentKind::Paused => (IconName::TriangleAlert, t.red),
        MomentKind::AskedYou | MomentKind::Answered => (IconName::Eye, t.yellow),
        MomentKind::Resumed => (IconName::Play, t.green),
        MomentKind::Reported => (IconName::Send, t.yellow),
        MomentKind::Ended => (IconName::Square, t.text_muted),
        MomentKind::StepStarted | MomentKind::StepDone | MomentKind::Back => match node.map(|node| &node.kind) {
            Some(NodeKind::RunTests { .. } | NodeKind::RunCommand { .. } | NodeKind::Build { .. }) => (IconName::SquareTerminal, hue),
            Some(kind) => (crate::flow_editor::node_card::kind_icon(kind), hue),
            None => (IconName::Braces, hue),
        },
    }
}

/// Whether a step works at `at` (a gap while one does isn't skipped).
fn busy(run: &RunRecord, at: u64) -> bool {
    run.frame(at).marks.values().any(|(mark, _)| matches!(mark, Mark::Running))
}

/// Each step's time on the track: `(node, from, to)`, one per activation.
pub fn segments(run: &RunRecord) -> Vec<(String, u64, u64)> {
    let mut open: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut out = Vec::new();
    for stamped in &run.events {
        if let Ev::Node { node, mark, .. } = &stamped.ev {
            match mark {
                Mark::Running => {
                    open.entry(node.clone()).or_insert(stamped.t);
                }
                Mark::Done | Mark::Failed | Mark::NeedsYou | Mark::Paused | Mark::Skipped => {
                    if let Some(from) = open.remove(node) {
                        out.push((node.clone(), from, stamped.t));
                    } else if *mark != Mark::Skipped {
                        // A check or a tool that says only when it's done: a sliver.
                        out.push((node.clone(), stamped.t, stamped.t));
                    }
                }
                _ => {}
            }
        }
    }
    let end = run.took_ms();
    out.extend(open.into_iter().map(|(node, from)| (node, from, end)));
    out.sort_by_key(|(_, from, _)| *from);
    out
}

/// The graph's overlay at `at`: node states, what isn't reached yet faded,
/// wires lit with what they carried, a loop's wire with its reason.
pub fn overlay_at(run: &RunRecord, flow: Option<&Flow>, at: u64) -> RunOverlay {
    let frame = run.frame(at);
    let mut nodes = std::collections::HashMap::new();
    if let Some(flow) = flow {
        for node in &flow.graph.nodes {
            let path = node.id.as_str();
            let state = frame.marks.get(path).map(|(mark, detail)| (state_of(*mark, detail.as_deref()), detail.clone()));
            let spend = frame.spend.get(path).copied().filter(|usd| *usd > 0.);
            let fix = frame.marks.get(path).and_then(|(mark, detail)| {
                (*mark == Mark::NeedsYou && detail.as_deref().is_some_and(|d| d.starts_with("Paused"))).then(|| detail.clone()).flatten()
            });
            nodes.insert(
                Arc::<str>::from(path),
                NodeRun {
                    state: state.as_ref().map_or(dove_agents::NodeState::Idle, |(state, _)| state.clone()),
                    detail: state.and_then(|(_, detail)| detail),
                    spend,
                    dim: !frame.marks.contains_key(path) && !node.kind.is_trigger(),
                    fix,
                    ..NodeRun::default()
                },
            );
        }
    }
    RunOverlay {
        nodes,
        lit: frame.lit.into_iter().map(|(wire, label)| (Arc::<str>::from(wire), label)).collect(),
        back: frame.back.map(|(wire, reason)| (Arc::<str>::from(wire), reason)),
        ..RunOverlay::default()
    }
}

fn state_of(mark: Mark, detail: Option<&str>) -> dove_agents::NodeState {
    use dove_agents::NodeState;
    match mark {
        Mark::Queued => NodeState::Queued,
        Mark::Running => NodeState::Running,
        Mark::Waiting => NodeState::Waiting,
        Mark::NeedsYou | Mark::Paused => NodeState::NeedsYou,
        Mark::Done => NodeState::Done,
        Mark::Failed => NodeState::Failed(detail.unwrap_or("failed").into()),
        Mark::Skipped => NodeState::Skipped,
    }
}

/// The run's graph in small (the Runs tab's detail, 296×108): each node a
/// tile with its colour and cost, wires as lines; a loop that went back red,
/// what the run didn't reach faded.
pub fn mini_graph(run: &RunRecord, t: &Tokens) -> AnyElement {
    const W: f32 = 296.;
    const H: f32 = 108.;
    const NODE: (f32, f32) = (56., 30.);
    let Some(flow) = run.flow() else { return div().w(px(W)).h(px(H)).into_any_element() };
    let graph = &flow.graph;
    let marks = run.marks();
    let spend = run.frame(u64::MAX).spend;
    let backs: std::collections::HashSet<String> = run
        .events
        .iter()
        .filter_map(|stamped| match &stamped.ev {
            Ev::Wire { wire, .. } if graph.wire(&dove_flow::WireId::new(wire.as_str())).is_some_and(|found| found.retry.is_some()) => {
                Some(wire.clone())
            }
            _ => None,
        })
        .collect();
    // Fit the nodes' places into the box.
    let (mut min, mut max) = ([f32::MAX; 2], [f32::MIN; 2]);
    for node in &graph.nodes {
        for axis in 0..2 {
            min[axis] = min[axis].min(node.at[axis]);
            max[axis] = max[axis].max(node.at[axis]);
        }
    }
    let span = [(max[0] - min[0]).max(1.), (max[1] - min[1]).max(1.)];
    let place = |at: [f32; 2]| -> (f32, f32) {
        let x = 6. + (at[0] - min[0]) / span[0] * (W - 12. - NODE.0);
        let y = 6. + (at[1] - min[1]) / span[1] * (H - 12. - NODE.1);
        (x, y)
    };
    let places: std::collections::HashMap<&str, (f32, f32)> = graph.nodes.iter().map(|node| (node.id.as_str(), place(node.at))).collect();
    // Each wire's ends and colour: a loop that went back red, a check's yes
    // that wraps down to the row below green (as the Flows page's cards).
    let lines: Vec<((f32, f32), (f32, f32), Hsla)> = graph
        .wires
        .iter()
        .filter(|wire| wire.kind != dove_flow::WireKind::CanTalk)
        .filter_map(|wire| {
            let from = places.get(wire.from.node.as_str())?;
            let to = places.get(wire.to.node.as_str())?;
            let reached = marks.contains_key(wire.to.node.as_str());
            let wraps = to.0 < from.0 && to.1 > from.1 + NODE.1;
            let color = if backs.contains(wire.id.as_str()) {
                t.red
            } else if wraps && matches!(wire.from.port.as_str(), "yes" | "approved" | "passed") {
                if reached { t.green } else { t.green.opacity(0.3) }
            } else if reached {
                t.code_text
            } else {
                t.code_text.opacity(0.3)
            };
            Some(((from.0 + NODE.0, from.1 + NODE.1 / 2.), (to.0, to.1 + NODE.1 / 2.), color))
        })
        .collect();
    let wires = canvas(
        move |_, _, _| {},
        move |bounds, _, window, _| {
            for ((x1, y1), (x2, y2), color) in &lines {
                let mut builder = PathBuilder::stroke(px(1.5));
                let start = bounds.origin + point(px(*x1), px(*y1));
                let end = bounds.origin + point(px(*x2), px(*y2));
                builder.move_to(start);
                if x2 < x1 {
                    // A wire to a row below wraps down between the rows; one
                    // that goes back on its row runs over the top.
                    let level = if *y2 > y1 + NODE.1 {
                        bounds.origin.y + px((y1 + y2) / 2.)
                    } else {
                        bounds.origin.y + px(y1.min(*y2) - NODE.1 / 2. - 4.)
                    };
                    builder.line_to(point(start.x + px(6.), start.y));
                    builder.line_to(point(start.x + px(6.), level));
                    builder.line_to(point(end.x - px(6.), level));
                    builder.line_to(point(end.x - px(6.), end.y));
                    builder.line_to(end);
                } else {
                    let mid = (start.x + end.x) / 2.;
                    builder.line_to(point(mid, start.y));
                    builder.line_to(point(mid, end.y));
                    builder.line_to(end);
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, *color);
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    let tiles = graph.nodes.iter().filter_map(|node| {
        let (x, y) = places.get(node.id.as_str()).copied()?;
        let hue = super::hue(super::color_of(node), t);
        let mark = marks.get(node.id.as_str()).map(|(mark, _)| *mark);
        let failed = matches!(mark, Some(Mark::Failed | Mark::Paused));
        let foot = match (mark, spend.get(node.id.as_str())) {
            (Some(Mark::Failed), _) => {
                marks.get(node.id.as_str()).and_then(|(_, detail)| detail.clone()).map(|detail| failed_short(&detail)).unwrap_or_default()
            }
            (_, Some(usd)) if *usd > 0. => runs::money(*usd),
            _ => String::new(),
        };
        // As the design's mini graph: "On task", "Report".
        let name = match &node.kind {
            NodeKind::ReportToYou(_) if node.name.trim().is_empty() => "Report".to_owned(),
            kind if kind.is_trigger() => dove_flow::diff::node_title(node),
            _ => dove_flow::validate::node_title(node, &flow.swarms),
        };
        Some(
            v_flex()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(NODE.0))
                .h(px(NODE.1))
                .rounded(px(5.))
                .bg(t.raised_bg)
                .when(failed, |this| this.border(px(1.5)).border_color(t.red))
                .when(!failed, |this| this.border_1().border_color(t.border_default))
                .when(mark.is_none() && !node.kind.is_trigger(), |this| this.opacity(0.4))
                .overflow_hidden()
                .child(
                    h_flex()
                        .w_full()
                        .h(px(14.))
                        .px(px(5.))
                        .bg(with_alpha(hue, 0x4d))
                        .child(div().truncate().text_size(px(9.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(name)),
                )
                .child(
                    h_flex().w_full().h(px(16.)).px(px(5.)).child(div().truncate().text_size(px(8.5)).text_color(t.text_muted).child(foot)),
                ),
        )
    });
    div()
        .relative()
        .w(px(W))
        .h(px(H))
        .rounded(px(8.))
        .bg(t.input_bg)
        .border_1()
        .border_color(t.border_subtle)
        .overflow_hidden()
        .child(wires)
        .children(tiles)
        .into_any_element()
}

/// "2 of 14 failed" → "2 failed".
fn failed_short(detail: &str) -> String {
    match detail.split_once(" of ") {
        Some((n, rest)) if rest.ends_with("failed") => format!("{n} failed"),
        _ => runs::excerpt(detail, 12),
    }
}

/// A message's cost as the moment panel writes it: "$0.012", "$0.004";
/// a dearer one as money ("$0.41").
fn message_cost(usd: f64) -> String {
    if usd < 0.1 { format!("${usd:.3}") } else { runs::money(usd) }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_flow::runs::{RunHead, Stamped, StartedBy};

    use super::*;

    fn record(events: Vec<Stamped>) -> RunRecord {
        RunRecord {
            head: RunHead {
                id: "r".into(),
                flow: dove_flow::FlowId::new("f"),
                flow_name: String::new(),
                number: 1,
                asked: String::new(),
                by: StartedBy::Task,
                try_run: false,
                session: None,
                started_at: 0,
                flow_file: String::new(),
                again_from: None,
            },
            events,
        }
    }

    fn node(t: u64, node: &str, mark: Mark) -> Stamped {
        Stamped { t, ev: Ev::Node { node: node.into(), mark, detail: None } }
    }

    #[test]
    fn the_track_has_a_segment_per_activation() {
        let run = record(vec![
            node(0, "a", Mark::Running),
            node(10, "a", Mark::Done),
            node(12, "b", Mark::Done),
            node(20, "a", Mark::Running),
            node(30, "c", Mark::Running),
        ]);
        assert_eq!(segments(&run), [("a".to_owned(), 0, 10), ("b".to_owned(), 12, 12), ("a".to_owned(), 20, 30), ("c".to_owned(), 30, 30)]);
        assert!(busy(&run, 25));
        assert!(!busy(&run, 11));
    }

    /// Dragging on the player's track scrubs the replay and leaves the graph
    /// behind the player where it was (#562).
    #[test]
    fn scrubbing_the_track_does_not_pan_the_graph() {
        use gpui_kit::component::Root;

        let flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
        let mut run = record(vec![node(0, "a", Mark::Running), node(60_000, "a", Mark::Done)]);
        run.head.flow_file = dove_flow::to_json(&flow);
        let run = Arc::new(run);

        let cx = gpui_test::TestAppContext::single();
        let (handle, replay) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            let mut replay = None;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(900.))))),
                ..Default::default()
            };
            let handle = cx
                .open_window(options, |window, cx| {
                    let view = cx.new(|cx| Replay::new(run, cx));
                    replay = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("the test platform opens windows");
            (handle, replay.expect("the window built the replay"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
        });

        let (track, pan_before, at_before) = vcx.update(|_, cx| {
            let replay = replay.read(cx);
            let canvas = replay.canvas.clone().expect("the run's flow parses, so the graph is drawn");
            (replay.track.get(), canvas.read(cx).viewport().pan, replay.at)
        });
        assert!(track.size.width > px(100.), "the track was laid out: {track:?}");

        let from = point(track.origin.x + track.size.width * 0.25, track.origin.y + track.size.height / 2.);
        let to = point(track.origin.x + track.size.width * 0.75, from.y + px(30.));
        vcx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        vcx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        vcx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();

        let (pan_after, at_after) = vcx.update(|_, cx| {
            let replay = replay.read(cx);
            (replay.canvas.as_ref().expect("still drawn").read(cx).viewport().pan, replay.at)
        });
        assert_ne!(at_after, at_before, "the drag scrubbed the replay");
        assert_eq!(pan_after, pan_before, "the graph behind the player did not pan");
    }

    #[test]
    fn a_failure_reads_short_on_its_tile() {
        assert_eq!(failed_short("2 of 14 failed"), "2 failed");
        assert_eq!(tokens_label(2100), "2.1K tokens");
        assert_eq!(short_count(18_200), "18.2K");
        assert_eq!(message_cost(0.012), "$0.012");
        assert_eq!(message_cost(0.41), "$0.41");
    }

    #[test]
    fn replay_node_status_handles_late_skip_marks_blank_details_and_future_steps() {
        let run = record(vec![
            node(100, "lead", Mark::Running),
            node(500, "lead", Mark::Done),
            Stamped { t: 550, ev: Ev::Node { node: "eng".into(), mark: Mark::Skipped, detail: Some("Lead did it alone.".into()) } },
            Stamped { t: 560, ev: Ev::Node { node: "blank".into(), mark: Mark::Skipped, detail: Some("   ".into()) } },
            Stamped { t: 600, ev: Ev::End { outcome: runs::Outcome::Success, cost: 0.01 } },
        ]);
        // At t=0 before `lead` started, future stats must not leak.
        assert_eq!(replay_node_status(&run, "lead", 0), ReplayNodeStatus::Message("Not reached yet at this moment.".into()));
        // Mid-run (t=100, before last moment t=500), an unreached node that ended Skipped says "Skipped in this run".
        assert_eq!(
            replay_node_status(&run, "eng", 100),
            ReplayNodeStatus::Skipped { label: "Skipped in this run", reason: "Lead did it alone.".into() }
        );
        // At t=500 (the last clickable moment, before settle's T_skip=550), `lead` has run and `eng` shows "Skipped".
        assert!(matches!(replay_node_status(&run, "lead", 500), ReplayNodeStatus::Ran(_)));
        assert_eq!(
            replay_node_status(&run, "eng", 500),
            ReplayNodeStatus::Skipped { label: "Skipped", reason: "Lead did it alone.".into() }
        );
        // At t=600, blank detail falls back to the non-empty default sentence.
        assert_eq!(
            replay_node_status(&run, "blank", 600),
            ReplayNodeStatus::Skipped { label: "Skipped", reason: "This step was skipped during this run.".into() }
        );

        // A ReportToYou or WaitForAll that entered Waiting before settle() emitted Skipped
        // after last_moment_t must show its skip reason rather than Ran(0s) or stale Waiting text.
        let late_wait = record(vec![
            node(100, "lead", Mark::Running),
            Stamped {
                t: 200,
                ev: Ev::Node { node: "report".into(), mark: Mark::Waiting, detail: Some("reports when the run ends".into()) },
            },
            Stamped { t: 250, ev: Ev::Node { node: "join".into(), mark: Mark::Waiting, detail: Some("1 of 2 arrived".into()) } },
            node(500, "lead", Mark::Done),
            Stamped {
                t: 550,
                ev: Ev::Node { node: "report".into(), mark: Mark::Skipped, detail: Some("not reported: the run finished".into()) },
            },
            Stamped { t: 560, ev: Ev::Node { node: "join".into(), mark: Mark::Skipped, detail: Some("Branch B never arrived.".into()) } },
            Stamped { t: 600, ev: Ev::End { outcome: runs::Outcome::Success, cost: 0.01 } },
        ]);
        assert_eq!(
            replay_node_status(&late_wait, "report", 500),
            ReplayNodeStatus::Skipped { label: "Skipped", reason: "not reported: the run finished".into() }
        );
        assert_eq!(
            replay_node_status(&late_wait, "join", 500),
            ReplayNodeStatus::Skipped { label: "Skipped", reason: "Branch B never arrived.".into() }
        );
        assert_eq!(
            replay_node_status(&late_wait, "join", 300),
            ReplayNodeStatus::Skipped { label: "Skipped in this run", reason: "Branch B never arrived.".into() }
        );
    }
}
