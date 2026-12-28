//! Live Agent Flow & Communication Graph (`AgentGraphView`) in Dove's FigCraft
//! aesthetic. Works for both Default Team (Flock) runs and Custom Flows:
//! - Deterministic zero-overlap layout ([`super::graph_layout::auto_layout`])
//! - Smooth animated marching dashes on active flow edges & agent talk lines
//! - Hover-to-isolate any agent and its connected talks
//! - Auto-derived 1-line TL;DR strip + `All | Talks | Needs you` filters
//! - `Graph | Timeline | Chat` mode switch
//! - `340px` right inspector for both agent nodes (inline approvals, live tool
//!   work log, touched files, open chat) and agent-to-agent conversation threads
//!   (chronological messages + inline steer box).

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{Approval, ApprovalKind, MessageKind};
use dove_flow::runs;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    graph_layout::{
        self, BusRoute, FlowRoute, GraphColor, GraphLayout, GraphNode, GraphScene, GraphStatus, GraphTalk, LoopRoute, PeerTalkRoute, Point2,
    },
    live::{LiveToolRow, summarize_tools},
};
use crate::{
    agents::AgentSession,
    kit::{Btn, spinner},
    panes::PaneDeps,
    tasks::{self, Answer},
    theme::{Tokens, tokens, with_alpha},
};

/// Animation tick interval for smooth marching dashes on active wires/talks (~30 fps).
const ANIM_TICK: Duration = Duration::from_millis(33);
const INSPECTOR_W: f32 = 340.0;

#[derive(Clone, Debug)]
pub enum AgentGraphEvent {
    /// Return to the previous view (Agents board or Runs list).
    Back,
    /// Switch to the task's chat view.
    OpenChat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphMode {
    Graph,
    Timeline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphFilter {
    All,
    Talks,
    NeedsYou,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedItem {
    Node(String),
    Talk(String),
}

pub struct AgentGraphView {
    deps: Option<PaneDeps>,
    session: Entity<AgentSession>,
    back_label: SharedString,
    mode: GraphMode,
    filter: GraphFilter,
    selected: Option<SelectedItem>,
    user_picked: bool,
    hovered_node: Option<String>,
    /// Pan offset in screen pixels relative to the canvas origin.
    pan: Point2,
    zoom: f32,
    /// Whether the user manually zoomed/panned; when `false`, the graph
    /// automatically fits wide flows into the available canvas viewport.
    user_camera: bool,
    drag_pan: Option<(Point<Pixels>, Point2)>,
    steer_input: Entity<InputState>,
    started: Instant,
    /// Watched worker session for live tool log of the selected node.
    watched_worker: Option<(String, Entity<AgentSession>, Subscription)>,
    _subscriptions: Vec<Subscription>,
    _animator: Option<Task<()>>,
}

impl EventEmitter<AgentGraphEvent> for AgentGraphView {}

impl AgentGraphView {
    pub fn new(
        session: Entity<AgentSession>,
        back_label: impl Into<SharedString>,
        deps: Option<PaneDeps>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let steer_input = cx.new(|cx| InputState::new(window, cx).placeholder("Steer this task or reply to thread…"));
        let subscriptions = vec![
            cx.observe(&session, |this, _, cx| {
                this.sync_watched_worker(cx);
                this.ensure_animator(cx);
                cx.notify();
            }),
            cx.subscribe_in(&steer_input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.send_steer(window, cx);
                }
            }),
        ];
        let mut view = Self {
            deps,
            session,
            back_label: back_label.into(),
            mode: GraphMode::Graph,
            filter: GraphFilter::All,
            selected: None,
            user_picked: false,
            hovered_node: None,
            pan: Point2::new(0.0, 0.0),
            zoom: 1.0,
            user_camera: false,
            drag_pan: None,
            steer_input,
            started: Instant::now(),
            watched_worker: None,
            _subscriptions: subscriptions,
            _animator: None,
        };
        view.sync_watched_worker(cx);
        view.ensure_animator(cx);
        view
    }

    fn should_animate(&self, cx: &App) -> bool {
        if self.mode != GraphMode::Graph || crate::motion::duration(Duration::from_millis(100), cx).is_zero() {
            return false;
        }
        let s = self.session.read(cx);
        if !super::session_can_run(s) {
            return false;
        }
        s.is_working()
            || s.flow().and_then(|f| f.run.as_ref()).is_some_and(|r| super::is_run_live(s, r))
            || s.subagents().iter().any(|sub| matches!(sub.status, dove_agents::Status::Working | dove_agents::Status::Starting))
    }

    fn ensure_animator(&mut self, cx: &mut Context<Self>) {
        if !self.should_animate(cx) {
            self._animator = None;
            return;
        }
        if self._animator.is_some() {
            return;
        }
        self._animator = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(ANIM_TICK).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        let active = this.should_animate(cx);
                        if active {
                            cx.notify();
                        } else {
                            this._animator = None;
                        }
                        active
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn sync_watched_worker(&mut self, cx: &mut Context<Self>) {
        let wanted = watched_worker_for(self.session.read(cx), self.selected.as_ref());
        if self.watched_worker.as_ref().map(|(n, _, _)| n.as_str()) == wanted.as_deref() {
            return;
        }
        self.watched_worker = wanted.map(|name| {
            let key: Arc<str> = Arc::from(name.as_str());
            let worker = self.session.update(cx, |s, cx| s.watch_worker(&key, cx));
            let sub = cx.observe(&worker, |_, _, cx| cx.notify());
            (name, worker, sub)
        });
    }

    fn select_node(&mut self, id: String, cx: &mut Context<Self>) {
        self.selected = Some(SelectedItem::Node(id));
        self.user_picked = true;
        self.sync_watched_worker(cx);
        cx.notify();
    }

    fn select_talk(&mut self, id: String, cx: &mut Context<Self>) {
        self.selected = Some(SelectedItem::Talk(id));
        self.user_picked = true;
        self.sync_watched_worker(cx);
        cx.notify();
    }

    fn send_steer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.steer_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.steer_input.update(cx, |input, cx| input.set_value("", window, cx));
        self.session.update(cx, |session, cx| {
            if session.is_busy() {
                session.steer(text, Vec::new(), cx);
            } else {
                session.prompt(text, Vec::new(), cx);
            }
        });
        cx.notify();
    }

    fn open_agent_chat(&mut self, agent_name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(deps) = &self.deps {
            let session = self.session.clone();
            let agent = agent_name.map(Arc::<str>::from);
            let _ = deps.workspace.update(cx, |ws, cx| ws.open_agent_chat(session, agent, window, cx));
        } else {
            cx.emit(AgentGraphEvent::OpenChat);
        }
    }

    fn open_file(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(deps) = &self.deps {
            let full = if path.is_absolute() { path } else { self.session.read(cx).cwd().join(path) };
            let _ = deps.workspace.update(cx, |ws, cx| ws.open_file(full, window, cx));
        }
    }

    fn resolved_selection(&self, scene: &GraphScene) -> SelectedItem {
        if let Some(sel) = &self.selected {
            match sel {
                SelectedItem::Node(id) if scene.nodes.iter().any(|n| n.id == *id) => return sel.clone(),
                SelectedItem::Talk(id) if scene.talks.iter().chain(&scene.loops).any(|t| t.id == *id) => return sel.clone(),
                _ => {}
            }
        }
        // Auto-follow: prioritize NeedsYou -> Working -> latest Talk -> first Node.
        if let Some(n) = scene.nodes.iter().find(|n| n.status == GraphStatus::NeedsYou) {
            return SelectedItem::Node(n.id.clone());
        }
        if let Some(n) = scene.nodes.iter().find(|n| n.status == GraphStatus::Working) {
            return SelectedItem::Node(n.id.clone());
        }
        if let Some(t) = scene.talks.last() {
            return SelectedItem::Talk(t.id.clone());
        }
        scene
            .nodes
            .first()
            .map(|n| SelectedItem::Node(n.id.clone()))
            .unwrap_or_else(|| SelectedItem::Node(graph_layout::LEAD_NODE_ID.to_owned()))
    }

    fn render_header(&self, scene: &GraphScene, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let talks_count = scene.talks.len() + scene.loops.len();
        let needs_count = scene.nodes.iter().filter(|n| n.status == GraphStatus::NeedsYou).count();
        let is_working = self.session.read(cx).is_working();

        let filter_pill = |id: &'static str, filter: GraphFilter, label: String| {
            let on = self.filter == filter;
            div()
                .id(id)
                .px(px(9.))
                .py(px(4.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if on { t.text } else { t.text_muted })
                .when(on, |d| d.bg(t.raised_bg).border_1().border_color(t.border_default))
                .cursor_pointer()
                .hover(|d| d.text_color(t.text))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.filter = filter;
                    cx.notify();
                }))
        };

        let mode_pill = |id: &'static str, label: &'static str, active: bool, on_click: Box<dyn Fn(&mut Self, &mut Context<Self>)>| {
            div()
                .id(id)
                .px(px(9.))
                .py(px(4.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if active { t.text } else { t.text_muted })
                .when(active, |d| d.bg(t.raised_bg).border_1().border_color(t.border_default))
                .cursor_pointer()
                .hover(|d| d.text_color(t.text))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        };

        h_flex()
            .flex_none()
            .w_full()
            .h(px(52.))
            .px(px(16.))
            .gap(px(10.))
            .items_center()
            .bg(t.chrome_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                Btn::new("graph-back", self.back_label.clone())
                    .icon(IconName::ChevronLeft)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentGraphEvent::Back))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).truncate().child(scene.title.clone()),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).truncate().child(scene.subtitle.clone())),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(with_alpha(t.green, 0x1a))
                    .border_1()
                    .border_color(with_alpha(t.green, 0x40))
                    .child(Icon::new(IconName::LayoutGrid).size(px(12.)).text_color(t.green))
                    .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.green).child("Auto-organized")),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(8.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .child(filter_pill("graph-filter-all", GraphFilter::All, "All".into()))
                    .child(filter_pill("graph-filter-talks", GraphFilter::Talks, format!("Talks ({talks_count})")))
                    .child(filter_pill(
                        "graph-filter-needs",
                        GraphFilter::NeedsYou,
                        if needs_count > 0 { format!("Needs you ({needs_count})") } else { "Needs you".into() },
                    )),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(8.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .child(mode_pill(
                        "graph-mode-graph",
                        "Graph",
                        self.mode == GraphMode::Graph,
                        Box::new(|this, cx| {
                            this.mode = GraphMode::Graph;
                            this.ensure_animator(cx);
                            cx.notify();
                        }),
                    ))
                    .child(mode_pill(
                        "graph-mode-timeline",
                        "Timeline",
                        self.mode == GraphMode::Timeline,
                        Box::new(|this, cx| {
                            this.mode = GraphMode::Timeline;
                            this.ensure_animator(cx);
                            cx.notify();
                        }),
                    ))
                    .child(mode_pill("graph-mode-chat", "Chat", false, Box::new(|_, cx| cx.emit(AgentGraphEvent::OpenChat)))),
            )
            .when(is_working, |row| {
                row.child(Btn::new("graph-stop", "Stop").icon(IconName::Square).on_click(cx.listener(|this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.cancel(cx));
                    cx.notify();
                })))
            })
            .into_any_element()
    }

    fn render_tldr_strip(&self, scene: &GraphScene, cx: &App) -> AnyElement {
        let t = tokens(cx);
        h_flex()
            .flex_none()
            .w_full()
            .px(px(16.))
            .py(px(7.))
            .gap(px(12.))
            .items_center()
            .justify_between()
            .bg(with_alpha(t.blue, 0x10))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(with_alpha(t.blue, 0x26))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.blue)
                            .child("TL;DR"),
                    )
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(t.text).truncate().child(scene.tldr.clone())),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(h_flex().items_center().gap(px(5.)).child(div().w(px(14.)).h(px(2.)).rounded(px(1.)).bg(t.blue)).child("Flow"))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().w(px(5.)).h(px(2.)).bg(t.purple))
                            .child(div().w(px(5.)).h(px(2.)).bg(t.purple))
                            .child("Talks"),
                    ),
            )
            .into_any_element()
    }

    fn effective_camera(&self, layout: &GraphLayout, window: &Window) -> (f32, Point2) {
        if self.user_camera {
            return (self.zoom, self.pan);
        }
        let vp = window.viewport_size();
        let avail_w = (f32::from(vp.width) - INSPECTOR_W - 24.0).max(400.0);
        let avail_h = (f32::from(vp.height) - 180.0).max(300.0);
        let fit_w = avail_w / layout.total_w.max(1.0);
        let fit_h = avail_h / layout.total_h.max(1.0);
        let zoom = fit_w.min(fit_h).clamp(0.58, 1.0);
        let pan_x = ((avail_w - layout.total_w * zoom) * 0.5).max(8.0);
        let pan_y = ((avail_h - layout.total_h * zoom) * 0.35).max(8.0);
        (zoom, Point2::new(pan_x, pan_y))
    }

    fn render_graph_canvas(
        &self,
        scene: &GraphScene,
        layout: &GraphLayout,
        selected: &SelectedItem,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let (zoom, pan) = self.effective_camera(layout, window);
        let hovered = self.hovered_node.clone();
        let filter = self.filter;
        let show_flow = filter != GraphFilter::Talks;
        let show_talks = filter != GraphFilter::NeedsYou;

        let mut connected: HashSet<String> = HashSet::new();
        if let Some(h) = &hovered {
            connected.insert(h.clone());
            for e in &scene.flow_edges {
                if e.from == *h || e.to == *h {
                    connected.insert(e.from.clone());
                    connected.insert(e.to.clone());
                }
            }
            for tk in scene.talks.iter().chain(&scene.loops) {
                if tk.from == *h || tk.to == *h {
                    connected.insert(tk.from.clone());
                    connected.insert(tk.to.clone());
                }
            }
        }

        let phase = if !self.should_animate(cx) { 0.0 } else { self.started.elapsed().as_secs_f32() * 26.0 };

        // Clone lightweight paint data for the canvas closure.
        let flow_paint: Vec<(Vec<Point2>, Hsla, f32, bool)> = if show_flow {
            layout
                .flow_routes
                .iter()
                .map(|fr: &FlowRoute| {
                    let e = &scene.flow_edges[fr.edge_index];
                    let to_needs = scene.nodes.iter().find(|n| n.id == e.to).is_some_and(|n| n.status == GraphStatus::NeedsYou);
                    let dim =
                        hovered.as_ref().is_some_and(|h| e.from != *h && e.to != *h) || (filter == GraphFilter::NeedsYou && !to_needs);
                    let base = if e.active {
                        t.blue
                    } else if e.done {
                        t.green
                    } else {
                        t.text_faint
                    };
                    let alpha = if dim {
                        0.14
                    } else if e.faded {
                        0.35
                    } else {
                        0.85
                    };
                    (fr.points.clone(), base.opacity(alpha), if e.active { 2.2 } else { 1.6 }, e.active)
                })
                .collect()
        } else {
            Vec::new()
        };

        let loop_paint: Vec<(Vec<Point2>, Point2, Point2, Hsla, f32)> = layout
            .loop_routes
            .iter()
            .map(|lr: &LoopRoute| {
                let lp = &scene.loops[lr.loop_index];
                let sel = *selected == SelectedItem::Talk(lp.id.clone());
                let dim = hovered.as_ref().is_some_and(|h| lp.from != *h && lp.to != *h);
                let alpha = if dim { 0.16 } else { 0.95 };
                (lr.points.clone(), lr.start, lr.end, t.yellow.opacity(alpha), if sel { 2.8 } else { 2.0 })
            })
            .collect();

        let peer_paint: Vec<(Point2, Point2, Hsla, f32)> = if show_talks {
            layout
                .peer_talk_routes
                .iter()
                .map(|pt: &PeerTalkRoute| {
                    let tk = &scene.talks[pt.talk_index];
                    let sel = *selected == SelectedItem::Talk(tk.id.clone());
                    let dim = hovered.as_ref().is_some_and(|h| tk.from != *h && tk.to != *h);
                    let alpha = if dim { 0.16 } else { 0.95 };
                    (Point2::new(pt.x, pt.y1), Point2::new(pt.x, pt.y2), t.purple.opacity(alpha), if sel { 2.8 } else { 2.0 })
                })
                .collect()
        } else {
            Vec::new()
        };

        let bus_paint: Vec<(Vec<Point2>, Point2, Point2, Hsla, f32)> = if show_talks {
            layout
                .bus_routes
                .iter()
                .map(|br: &BusRoute| {
                    let tk = &scene.talks[br.talk_index];
                    let sel = *selected == SelectedItem::Talk(tk.id.clone());
                    let dim = hovered.as_ref().is_some_and(|h| tk.from != *h && tk.to != *h);
                    let base = if tk.kind == MessageKind::Result { t.green } else { t.purple };
                    let alpha = if dim { 0.14 } else { 0.92 };
                    (br.points.clone(), br.start, br.end, base.opacity(alpha), if sel { 2.8 } else { 1.8 })
                })
                .collect()
        } else {
            Vec::new()
        };

        let has_bus = show_talks && !layout.bus_routes.is_empty();
        let bus_top_y = layout.bus_top_y;
        let total_w = layout.total_w;
        let grid_color = t.surface_subtle;
        let bus_sep_color = t.border_strong;
        let bg_color = t.panel_bg;

        let to_world_px = |p: Point2| -> (f32, f32) { (p.x * zoom + pan.x, p.y * zoom + pan.y) };

        let lines_layer = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, bg_color));
                // Subtle 24px grid matching FigCraft prototype
                let step = (24.0 * zoom).max(12.0);
                let mut gx = pan.x.rem_euclid(step);
                while gx < f32::from(bounds.size.width) {
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x + px(gx), bounds.origin.y), size(px(1.), bounds.size.height)),
                        grid_color,
                    ));
                    gx += step;
                }
                let mut gy = pan.y.rem_euclid(step);
                while gy < f32::from(bounds.size.height) {
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.origin.x, bounds.origin.y + px(gy)), size(bounds.size.width, px(1.))),
                        grid_color,
                    ));
                    gy += step;
                }

                let map_pt = |p: Point2| -> Point<Pixels> {
                    point(bounds.origin.x + px(p.x * zoom + pan.x), bounds.origin.y + px(p.y * zoom + pan.y))
                };

                // Bus separator line
                if has_bus {
                    let y = bus_top_y - 8.0;
                    paint_dashed_polyline(
                        &[Point2::new(20.0, y), Point2::new(total_w - 20.0, y)],
                        map_pt,
                        1.0,
                        4.0 * zoom,
                        5.0 * zoom,
                        0.0,
                        bus_sep_color,
                        window,
                    );
                }

                // 1. Flow routes
                for (pts, color, width, active) in &flow_paint {
                    if *active {
                        paint_dashed_polyline(pts, map_pt, *width * zoom, 8.0 * zoom, 5.0 * zoom, phase, *color, window);
                    } else {
                        paint_solid_polyline(pts, map_pt, *width * zoom, *color, window);
                    }
                }

                // 2. Top Loop Corridor routes
                for (pts, start, end, color, width) in &loop_paint {
                    paint_dashed_polyline(pts, map_pt, *width * zoom, 6.0 * zoom, 5.0 * zoom, phase * 0.85, *color, window);
                    paint_dot(map_pt(*start), 3.5 * zoom, *color, window);
                    paint_dot(map_pt(*end), 3.5 * zoom, *color, window);
                }

                // 3. Adjacent Peer-Talk Slots
                for (p1, p2, color, width) in &peer_paint {
                    paint_dashed_polyline(&[*p1, *p2], map_pt, *width * zoom, 6.0 * zoom, 4.5 * zoom, phase * 0.85, *color, window);
                    paint_dot(map_pt(*p1), 3.5 * zoom, *color, window);
                    paint_dot(map_pt(*p2), 3.5 * zoom, *color, window);
                }

                // 4. Bottom Talk Bus
                for (pts, start, end, color, width) in &bus_paint {
                    paint_dashed_polyline(pts, map_pt, *width * zoom, 6.0 * zoom, 5.0 * zoom, phase * 0.85, *color, window);
                    paint_dot(map_pt(*start), 3.5 * zoom, *color, window);
                    paint_dot(map_pt(*end), 3.5 * zoom, *color, window);
                }
            },
        )
        .absolute()
        .inset_0();

        // Build overlays: column headers, flow edge labels, node cards, talk & loop pills.
        let mut overlays: Vec<AnyElement> = Vec::new();

        for (i, ch) in layout.col_headers.iter().enumerate() {
            let (x, y) = to_world_px(Point2::new(ch.x, ch.y));
            overlays.push(
                div()
                    .id(("graph-col-hdr", i))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(ch.w * zoom))
                    .px(px(4.))
                    .text_size(px((10.5 * zoom).max(9.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_muted)
                    .child(ch.name.clone())
                    .into_any_element(),
            );
        }

        if has_bus {
            let (bx, by) = to_world_px(Point2::new(28.0, bus_top_y - 23.0));
            overlays.push(
                div()
                    .absolute()
                    .left(px(bx))
                    .top(px(by))
                    .text_size(px((10. * zoom).max(8.5)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text_faint)
                    .child("CROSS-STAGE MESSAGES")
                    .into_any_element(),
            );
        }

        // Flow edge midpoint labels
        if show_flow {
            for fr in &layout.flow_routes {
                let edge = &scene.flow_edges[fr.edge_index];
                let Some(label) = &edge.label else { continue };
                if hovered.as_ref().is_some_and(|h| edge.from != *h && edge.to != *h) {
                    continue;
                }
                let (lx, ly) = to_world_px(fr.label_pos);
                overlays.push(
                    div()
                        .absolute()
                        .left(px(lx - 26.0 * zoom))
                        .top(px(ly - 8.0 * zoom))
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border_default)
                        .text_size(px((10. * zoom).max(8.5)))
                        .text_color(t.text_muted)
                        .whitespace_nowrap()
                        .child(label.clone())
                        .into_any_element(),
                );
            }
        }

        // Node Cards
        for (ix, node) in scene.nodes.iter().enumerate() {
            let Some(pos) = layout.positions.get(&node.id) else { continue };
            let (nx, ny) = to_world_px(Point2::new(pos.rect.x, pos.rect.y));
            let is_sel = *selected == SelectedItem::Node(node.id.clone());
            let dim = hovered.as_ref().is_some_and(|_| !connected.contains(&node.id))
                || (filter == GraphFilter::NeedsYou && node.status != GraphStatus::NeedsYou)
                || node.status == GraphStatus::Queued;
            let accent = color_token(node.color, &t);
            let border_color = if is_sel {
                t.blue
            } else {
                match node.status {
                    GraphStatus::NeedsYou => t.yellow,
                    GraphStatus::Working => with_alpha(t.blue, 0xb8),
                    GraphStatus::Done => with_alpha(t.green, 0x80),
                    GraphStatus::Failed => t.red,
                    _ => t.border_default,
                }
            };
            let node_id_click = node.id.clone();
            let node_id_hover = node.id.clone();

            overlays.push(
                div()
                    .id(("graph-node", ix))
                    .absolute()
                    .left(px(nx))
                    .top(px(ny))
                    .w(px(pos.rect.w * zoom))
                    .h(px(pos.rect.h * zoom))
                    .rounded(px(11. * zoom))
                    .bg(t.raised_bg)
                    .border(px(if is_sel { 2. } else { 1. }))
                    .border_color(border_color)
                    .overflow_hidden()
                    .cursor_pointer()
                    .opacity(if dim { 0.36 } else { 1.0 })
                    .flex()
                    .flex_col()
                    .justify_between()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_node(node_id_click.clone(), cx);
                    }))
                    .on_hover(cx.listener(move |this, inside: &bool, _, cx| {
                        if *inside {
                            if this.hovered_node.as_deref() != Some(node_id_hover.as_str()) {
                                this.hovered_node = Some(node_id_hover.clone());
                                cx.notify();
                            }
                        } else if this.hovered_node.as_deref() == Some(node_id_hover.as_str()) {
                            this.hovered_node = None;
                            cx.notify();
                        }
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .px(px(10. * zoom))
                            .py(px(6. * zoom))
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .bg(with_alpha(accent, 0x1c))
                            .border_b_1()
                            .border_color(t.border_subtle)
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().flex_none().size(px(7. * zoom)).rounded_full().bg(accent))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px((12. * zoom).max(10.)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child(node.name.clone()),
                                    ),
                            )
                            .child(render_status_badge(node.status, zoom, &t)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .px(px(10. * zoom))
                            .py(px(6. * zoom))
                            .justify_between()
                            .child(div().text_size(px((11.5 * zoom).max(9.5))).text_color(t.text).truncate().child(node.tldr.clone()))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px((10.5 * zoom).max(9.)))
                                            .text_color(t.text_muted)
                                            .child(node.meta.clone()),
                                    )
                                    .when(node.talk_count > 0, |r| {
                                        r.child(
                                            div()
                                                .flex_none()
                                                .text_size(px((10.5 * zoom).max(9.)))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.purple)
                                                .child(format!("💬 {}", node.talk_count)),
                                        )
                                    }),
                            ),
                    )
                    .into_any_element(),
            );
        }

        // Talk & Loop clickable pills
        let mut push_pill = |el_id: (&'static str, usize), talk: &GraphTalk, center: Point2, is_loop: bool| {
            let sel = *selected == SelectedItem::Talk(talk.id.clone());
            let dim = hovered.as_ref().is_some_and(|h| talk.from != *h && talk.to != *h);
            let (px_x, px_y) = to_world_px(center);
            let est_w = (talk.pill.chars().count() as f32 * 6.4 + 22.0).clamp(72.0, 200.0) * zoom;
            let pill_h = 22.0 * zoom;
            let talk_id = talk.id.clone();
            let (bg, fg, bd) = if sel {
                if is_loop { (t.yellow, t.on_warning, t.yellow) } else { (t.blue, t.on_primary, t.blue) }
            } else if is_loop {
                (t.raised_bg, t.text, with_alpha(t.yellow, 0x99))
            } else {
                (t.raised_bg, t.text, with_alpha(t.purple, 0x88))
            };
            overlays.push(
                div()
                    .id(el_id)
                    .absolute()
                    .left(px(px_x - est_w * 0.5))
                    .top(px(px_y - pill_h * 0.5))
                    .w(px(est_w))
                    .h(px(pill_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(8.))
                    .rounded_full()
                    .bg(bg)
                    .border_1()
                    .border_color(bd)
                    .text_size(px((11. * zoom).max(9.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .opacity(if dim { 0.16 } else { 1.0 })
                    .cursor_pointer()
                    .truncate()
                    .child(talk.pill.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_talk(talk_id.clone(), cx);
                    }))
                    .into_any_element(),
            );
        };

        for (i, lr) in layout.loop_routes.iter().enumerate() {
            push_pill(("graph-loop-pill", i), &scene.loops[lr.loop_index], lr.pill_pos, true);
        }
        if show_talks {
            for (i, pt) in layout.peer_talk_routes.iter().enumerate() {
                push_pill(("graph-peer-pill", i), &scene.talks[pt.talk_index], pt.pill_pos, false);
            }
            for (i, br) in layout.bus_routes.iter().enumerate() {
                push_pill(("graph-bus-pill", i), &scene.talks[br.talk_index], br.pill_pos, false);
            }
        }

        let bottom_bar = h_flex()
            .absolute()
            .left(px(12.))
            .right(px(12.))
            .bottom(px(10.))
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(with_alpha(t.chrome_bg, 0xe8))
            .border_1()
            .border_color(t.border_subtle)
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .truncate()
                    .child("Hover any agent to isolate its talks · Click a pill to read the thread · Drag to pan"),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("graph-zoom-out")
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(t.surface_active)
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .child("−")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.zoom = (zoom - 0.1).clamp(0.45, 1.4);
                                this.pan = pan;
                                this.user_camera = true;
                                cx.notify();
                            })),
                    )
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("{}%", (zoom * 100.0).round() as i32)))
                    .child(
                        div()
                            .id("graph-zoom-in")
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(t.surface_active)
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .child("+")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.zoom = (zoom + 0.1).clamp(0.45, 1.4);
                                this.pan = pan;
                                this.user_camera = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("graph-zoom-fit")
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(t.surface_active)
                            .text_size(px(11.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .child("Fit")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.user_camera = false;
                                this.zoom = 1.0;
                                this.pan = Point2::new(0.0, 0.0);
                                cx.notify();
                            })),
                    ),
            );

        div()
            .id("agent-graph-canvas")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .bg(t.panel_bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, _| {
                    if !this.user_camera {
                        this.zoom = zoom;
                        this.pan = pan;
                        this.user_camera = true;
                    }
                    this.drag_pan = Some((event.position, this.pan));
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some((start_pos, start_pan)) = this.drag_pan {
                    if event.pressed_button == Some(MouseButton::Left) {
                        this.pan = Point2::new(
                            start_pan.x + f32::from(event.position.x - start_pos.x),
                            start_pan.y + f32::from(event.position.y - start_pos.y),
                        );
                        cx.notify();
                    } else {
                        this.drag_pan = None;
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    this.drag_pan = None;
                }),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                if !this.user_camera {
                    this.zoom = zoom;
                    this.pan = pan;
                    this.user_camera = true;
                }
                let delta = event.delta.pixel_delta(px(20.));
                this.pan = Point2::new(this.pan.x + f32::from(delta.x), this.pan.y + f32::from(delta.y));
                cx.notify();
            }))
            .child(lines_layer)
            .child(div().absolute().inset_0().children(overlays))
            .child(bottom_bar)
            .into_any_element()
    }

    fn render_timeline(&self, scene: &GraphScene, selected: &SelectedItem, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (lanes, talks) = graph_layout::build_timeline(self.session.read(cx), scene);
        let total_ms = self.session.read(cx).elapsed().as_millis().max(1_000) as u64;
        let ticks = [
            "0:00".to_owned(),
            runs::took(total_ms / 4, false),
            runs::took(total_ms / 2, false),
            runs::took(total_ms * 3 / 4, false),
            format!("{} (now)", runs::took(total_ms, false)),
        ];

        let mut rows = v_flex().gap(px(10.)).w_full();
        for (ix, lane) in lanes.iter().enumerate() {
            let accent = color_token(lane.color, &t);
            let is_sel = *selected == SelectedItem::Node(lane.node_id.clone());
            let dim = lane.status == GraphStatus::Queued;
            let node_id = lane.node_id.clone();
            let start_frac = if lane.start_frac.is_finite() { lane.start_frac } else { 0.0 };
            let end_frac = if lane.end_frac.is_finite() { lane.end_frac } else { start_frac };
            let left_pct = (start_frac * 100.0).clamp(0.0, 95.0);
            let width_pct = ((end_frac - start_frac) * 100.0).clamp(5.0, (100.0 - left_pct).max(5.0));

            rows = rows.child(
                h_flex()
                    .id(("timeline-lane", ix))
                    .w_full()
                    .items_center()
                    .gap(px(12.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.select_node(node_id.clone(), cx)))
                    .child(
                        h_flex()
                            .flex_none()
                            .w(px(132.))
                            .items_center()
                            .gap(px(7.))
                            .child(div().flex_none().size(px(8.)).rounded_full().bg(accent))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                    .text_color(if is_sel { t.text } else { t.text_secondary })
                                    .child(lane.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h(px(36.))
                            .rounded(px(8.))
                            .bg(t.raised_bg)
                            .border_1()
                            .border_color(if is_sel { t.blue } else { t.border_subtle })
                            .overflow_hidden()
                            .child(
                                div()
                                    .absolute()
                                    .top(px(4.))
                                    .bottom(px(4.))
                                    .left(relative(left_pct / 100.0))
                                    .w(relative(width_pct / 100.0))
                                    .px(px(8.))
                                    .rounded(px(6.))
                                    .bg(with_alpha(accent, if dim { 0x1c } else { 0x33 }))
                                    .border_1()
                                    .border_color(with_alpha(accent, if dim { 0x55 } else { 0xcc }))
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .truncate()
                                            .child(lane.label.clone()),
                                    ),
                            ),
                    ),
            );
        }

        let timeline_markers = (!talks.is_empty()).then(|| {
            div().absolute().top_0().bottom_0().left(px(144.)).right_0().children(talks.iter().enumerate().map(|(ix, tk)| {
                let sel = *selected == SelectedItem::Talk(tk.talk_id.clone());
                let id = tk.talk_id.clone();
                v_flex()
                    .id(("timeline-marker", ix))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(tk.frac))
                    .items_center()
                    .child(
                        div()
                            .id(("timeline-marker-pill", ix))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(if sel { t.blue } else { t.raised_bg })
                            .border_1()
                            .border_color(if sel { t.blue } else { with_alpha(t.purple, 0xaa) })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if sel { t.on_primary } else { t.text })
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .child(tk.label.clone())
                            .on_click(cx.listener(move |this, _, _, cx| this.select_talk(id.clone(), cx))),
                    )
                    .child(div().w(px(2.)).flex_1().bg(with_alpha(t.purple, 0x66)))
            }))
        });

        let talk_chips = (!talks.is_empty()).then(|| {
            v_flex()
                .gap(px(8.))
                .pt(px(14.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .child("AGENT-TO-AGENT TALKS ON TIMELINE"),
                )
                .child(h_flex().flex_wrap().gap(px(8.)).children(talks.iter().enumerate().map(|(ix, tk)| {
                    let sel = *selected == SelectedItem::Talk(tk.talk_id.clone());
                    let id = tk.talk_id.clone();
                    div()
                        .id(("timeline-talk", ix))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded_full()
                        .bg(if sel { t.blue } else { t.raised_bg })
                        .border_1()
                        .border_color(if sel { t.blue } else { with_alpha(t.purple, 0x88) })
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if sel { t.on_primary } else { t.text })
                        .cursor_pointer()
                        .child(tk.label.clone())
                        .on_click(cx.listener(move |this, _, _, cx| this.select_talk(id.clone(), cx)))
                })))
        });

        div()
            .id("agent-timeline-body")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(20.))
            .bg(t.panel_bg)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(14.))
                    .child(h_flex().w_full().pl(px(144.)).justify_between().text_size(px(11.)).text_color(t.text_muted).children(
                        ticks.into_iter().enumerate().map(|(ix, label)| {
                            div().when(ix == 4, |d| d.text_color(t.blue).font_weight(FontWeight::SEMIBOLD)).child(label)
                        }),
                    ))
                    .child(div().relative().w_full().pt(px(22.)).child(rows).children(timeline_markers))
                    .children(talk_chips),
            )
            .into_any_element()
    }

    fn render_inspector(&self, scene: &GraphScene, selected: &SelectedItem, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let body = match selected {
            SelectedItem::Talk(talk_id) => {
                if let Some(talk) = scene.talks.iter().chain(&scene.loops).find(|tk| tk.id == *talk_id) {
                    self.render_talk_inspector(scene, talk, &t, cx)
                } else if let Some(node) = scene.nodes.first() {
                    self.render_node_inspector(scene, node, &t, cx)
                } else {
                    div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child("No active agents yet.").into_any_element()
                }
            }
            SelectedItem::Node(node_id) => {
                let node = scene.nodes.iter().find(|n| n.id == *node_id).or_else(|| scene.nodes.first());
                match node {
                    Some(node) => self.render_node_inspector(scene, node, &t, cx),
                    None => div().p(px(16.)).text_size(px(12.)).text_color(t.text_muted).child("No active agents yet.").into_any_element(),
                }
            }
        };

        v_flex()
            .flex_none()
            .w(px(INSPECTOR_W))
            .h_full()
            .bg(t.chrome_bg)
            .border_l_1()
            .border_color(t.border_subtle)
            .child(body)
            .into_any_element()
    }

    fn render_talk_inspector(&self, scene: &GraphScene, talk: &GraphTalk, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let from_name = scene.nodes.iter().find(|n| n.id == talk.from).map_or(talk.from.as_str(), |n| n.name.as_str());
        let to_name = scene.nodes.iter().find(|n| n.id == talk.to).map_or(talk.to.as_str(), |n| n.name.as_str());
        let msg_count = talk.messages.len();
        let accent = if talk.is_loop { t.yellow } else { t.purple };

        let mut thread = v_flex().gap(px(10.)).w_full();
        if talk.messages.is_empty() {
            thread = thread.child(
                div()
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(t.panel_bg)
                    .border_1()
                    .border_color(t.border_subtle)
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(if talk.is_loop {
                        "Loop wire connecting these stages. Messages appear here when the loop fires."
                    } else {
                        "Configured communication link. Live messages between these agents will stream here."
                    }),
            );
        } else {
            for (ix, m) in talk.messages.iter().enumerate() {
                let kind_label = match m.kind {
                    MessageKind::Question => "Question",
                    MessageKind::Answer => "Answer",
                    MessageKind::Handoff => "Handoff",
                    MessageKind::Result => "Result",
                    MessageKind::Message => "Message",
                };
                thread = thread.child(
                    v_flex()
                        .id(("talk-msg", ix))
                        .p(px(11.))
                        .gap(px(6.))
                        .rounded(px(8.))
                        .bg(t.panel_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.text)
                                        .child(format!("{} → {}", m.from_name, m.to_name)),
                                )
                                .child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(t.raised_bg)
                                        .border_1()
                                        .border_color(t.border_subtle)
                                        .text_size(px(10.5))
                                        .text_color(t.text_muted)
                                        .child(kind_label),
                                ),
                        )
                        .child(div().text_size(px(12.)).text_color(t.text_secondary).child(m.body.clone())),
                );
            }
        }

        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .p(px(14.))
                    .gap(px(4.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(accent).child(if talk.is_loop {
                                "FEEDBACK LOOP"
                            } else {
                                "AGENT CONVERSATION"
                            }))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(format!("{msg_count} {}", if msg_count == 1 { "msg" } else { "msgs" })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(format!("{from_name} ↔ {to_name}")),
                    )
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(talk.summary.clone())),
            )
            .child(div().id("inspector-talk-scroll").flex_1().min_h_0().overflow_y_scroll().p(px(14.)).child(thread))
            .child(
                h_flex()
                    .flex_none()
                    .p(px(12.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .bg(t.panel_bg)
                            .border_1()
                            .border_color(t.border_default)
                            .child(Input::new(&self.steer_input).appearance(false).px_0().py_0().text_size(px(12.))),
                    )
                    .child(
                        Btn::new("steer-send", "Send").primary().on_click(cx.listener(|this, _, window, cx| this.send_steer(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_node_inspector(&self, scene: &GraphScene, node: &GraphNode, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let accent = color_token(node.color, t);
        let session = self.session.read(cx);
        let related: Vec<&GraphTalk> = scene.talks.iter().chain(&scene.loops).filter(|tk| tk.from == node.id || tk.to == node.id).collect();

        // Matching pending approvals for this node (or lead).
        let approvals: Vec<Approval> = session
            .approvals()
            .filter(|ap| {
                if node.is_lead {
                    true
                } else if let Some(name) = &node.agent_name {
                    ap.title.contains(name.as_str())
                } else {
                    ap.title.contains(&node.name)
                }
            })
            .cloned()
            .collect();

        // Live tool rows & touched files from watched worker or lead transcript.
        let (tool_rows, files): (Vec<LiveToolRow>, Vec<PathBuf>) = if let Some((watched_name, worker, _)) = &self.watched_worker
            && node.agent_name.as_deref() == Some(watched_name.as_str())
        {
            summarize_tools(worker.read(cx).items(), 10)
        } else if node.is_lead {
            summarize_tools(session.items(), 10)
        } else {
            (Vec::new(), Vec::new())
        };

        let mut content = v_flex().gap(px(14.)).w_full();

        // Inline Needs You / Approval cards
        for (ix, ap) in approvals.into_iter().enumerate() {
            let ap_id = ap.id.clone();
            let allow_once = tasks::option_for(&ap, Answer::Allow);
            let allow_always = tasks::option_for(&ap, Answer::AlwaysAllow);
            let deny_opt = tasks::option_for(&ap, Answer::Deny);
            let choices: Vec<(Arc<str>, String)> = ap
                .options
                .iter()
                .filter(|o| matches!(o.kind, ApprovalKind::Choice | ApprovalKind::Pick))
                .map(|o| (o.id.clone(), o.label.clone()))
                .collect();

            let mut buttons = h_flex().flex_wrap().gap(px(6.));
            if let Some(opt) = allow_once {
                let id = ap_id.clone();
                buttons = buttons.child(Btn::new(("ap-allow", ix), "Allow once").primary().on_click(cx.listener(move |this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.respond(id.clone(), opt.clone(), cx));
                    cx.notify();
                })));
            }
            if let Some(opt) = allow_always {
                let id = ap_id.clone();
                buttons = buttons.child(Btn::new(("ap-always", ix), "Always allow").on_click(cx.listener(move |this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.respond(id.clone(), opt.clone(), cx));
                    cx.notify();
                })));
            }
            if let Some(opt) = deny_opt {
                let id = ap_id.clone();
                buttons = buttons.child(Btn::new(("ap-deny", ix), "Deny").on_click(cx.listener(move |this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.respond(id.clone(), opt.clone(), cx));
                    cx.notify();
                })));
            }
            for (ci, (opt_id, label)) in choices.into_iter().enumerate() {
                let id = ap_id.clone();
                buttons = buttons.child(Btn::new(("ap-choice", ix * 16 + ci), label).on_click(cx.listener(move |this, _, _, cx| {
                    this.session.update(cx, |s, cx| s.respond(id.clone(), opt_id.clone(), cx));
                    cx.notify();
                })));
            }

            content = content.child(
                v_flex()
                    .p(px(11.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(with_alpha(t.yellow, 0x16))
                    .border_1()
                    .border_color(with_alpha(t.yellow, 0x66))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.yellow)
                            .child(format!("Waiting on you · {}", ap.title)),
                    )
                    .when_some(ap.detail.filter(|d| !d.trim().is_empty()), |box_el, detail| {
                        box_el.child(
                            div()
                                .p(px(7.))
                                .rounded(px(5.))
                                .bg(t.panel_bg)
                                .border_1()
                                .border_color(t.border_subtle)
                                .text_size(px(11.))
                                .text_color(t.text_secondary)
                                .child(detail),
                        )
                    })
                    .child(buttons),
            );
        }

        // TL;DR section
        content = content.child(
            v_flex()
                .gap(px(4.))
                .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("TL;DR"))
                .child(div().text_size(px(12.)).text_color(t.text).child(node.detail.clone())),
        );

        // Live work log
        if !tool_rows.is_empty() {
            let mut log_list = v_flex().gap(px(4.));
            for row in tool_rows.iter().rev().take(8) {
                let running = row.status == dove_agents::ToolStatus::Running;
                let failed = row.status == dove_agents::ToolStatus::Failed;
                let glyph_color = if running {
                    t.blue
                } else if failed {
                    t.red
                } else {
                    t.green
                };
                log_list = log_list.child(
                    h_flex()
                        .px(px(8.))
                        .py(px(5.))
                        .gap(px(7.))
                        .rounded(px(6.))
                        .bg(t.panel_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .items_center()
                        .child(div().text_size(px(11.)).text_color(glyph_color).child(if running {
                            "◌"
                        } else if failed {
                            "✕"
                        } else {
                            "✓"
                        }))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.text).child(row.title.clone()))
                        .when_some(row.detail.clone(), |r, det| r.child(div().text_size(px(10.5)).text_color(t.text_muted).child(det))),
                );
            }
            content = content.child(
                v_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("Live work log"))
                    .child(log_list),
            );
        }

        // Touched files
        if !files.is_empty() {
            let cwd = session.cwd().to_path_buf();
            content = content.child(
                v_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("Files touched"))
                    .child(h_flex().flex_wrap().gap(px(5.)).children(files.into_iter().enumerate().map(|(ix, path)| {
                        let label = path.strip_prefix(&cwd).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                        div()
                            .id(("graph-file", ix))
                            .px(px(7.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(t.panel_bg)
                            .border_1()
                            .border_color(t.border_subtle)
                            .text_size(px(11.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|d| d.border_color(t.blue).text_color(t.text))
                            .child(label)
                            .on_click(cx.listener(move |this, _, window, cx| this.open_file(path.clone(), window, cx)))
                    }))),
            );
        }

        // Talking with quick jumps
        if !related.is_empty() {
            let mut talk_list = v_flex().gap(px(6.));
            for (ix, tk) in related.iter().enumerate() {
                let id = tk.id.clone();
                talk_list = talk_list.child(
                    v_flex()
                        .id(("node-rel-talk", ix))
                        .p(px(9.))
                        .gap(px(2.))
                        .rounded(px(7.))
                        .bg(t.panel_bg)
                        .border_1()
                        .border_color(t.border_subtle)
                        .cursor_pointer()
                        .hover(|d| d.border_color(t.blue))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(tk.pill.clone()))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).truncate().child(tk.summary.clone()))
                        .on_click(cx.listener(move |this, _, _, cx| this.select_talk(id.clone(), cx))),
                );
            }
            content = content.child(
                v_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child("Talking with"))
                    .child(talk_list),
            );
        }

        let agent_for_chat = node.agent_name.clone();
        let chat_label = format!("Open {}'s chat ↗", node.name);

        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .p(px(14.))
                    .gap(px(5.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(div().flex_none().size(px(9.)).rounded_full().bg(accent))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text)
                                            .child(node.name.clone()),
                                    ),
                            )
                            .child(render_status_badge(node.status, 1.0, t)),
                    )
                    .child(
                        div().text_size(px(11.5)).text_color(t.text_muted).truncate().child(format!("{} · {}", node.role_label, node.meta)),
                    ),
            )
            .child(div().id("inspector-node-scroll").flex_1().min_h_0().overflow_y_scroll().p(px(14.)).child(content))
            .child(
                h_flex()
                    .flex_none()
                    .p(px(12.))
                    .gap(px(8.))
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(Btn::new("open-node-chat", chat_label).on_click(cx.listener(move |this, _, window, cx| {
                        this.open_agent_chat(agent_for_chat.clone(), window, cx);
                    }))),
            )
            .into_any_element()
    }
}

impl Render for AgentGraphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = tasks::title(self.session.read(cx)).to_string();
        let scene = graph_layout::build_from_session(self.session.read(cx), &title, cx);
        let layout = graph_layout::auto_layout(&scene);
        let selected = self.resolved_selection(&scene);

        let main_area = match self.mode {
            GraphMode::Graph => self.render_graph_canvas(&scene, &layout, &selected, window, cx),
            GraphMode::Timeline => self.render_timeline(&scene, &selected, cx),
        };

        v_flex()
            .id("agent-graph-view")
            .size_full()
            .bg(tokens(cx).panel_bg)
            .child(self.render_header(&scene, cx))
            .child(self.render_tldr_strip(&scene, cx))
            .child(h_flex().flex_1().min_h_0().w_full().child(main_area).child(self.render_inspector(&scene, &selected, cx)))
    }
}

fn color_token(color: GraphColor, t: &Tokens) -> Hsla {
    match color {
        GraphColor::Blue => t.blue,
        GraphColor::Teal => t.teal,
        GraphColor::Purple => t.purple,
        GraphColor::Amber => t.yellow,
        GraphColor::Green => t.green,
        GraphColor::Pink => t.pink,
        GraphColor::Orange => t.orange,
        GraphColor::Grey => t.text_muted,
    }
}

fn render_status_badge(status: GraphStatus, zoom: f32, t: &Tokens) -> AnyElement {
    let text_sz = px((10.5 * zoom).max(9.));
    match status {
        GraphStatus::Working => h_flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(spinner((11. * zoom).max(9.), t.blue))
            .child(div().text_size(text_sz).font_weight(FontWeight::MEDIUM).text_color(t.blue).child(status.badge()))
            .into_any_element(),
        GraphStatus::NeedsYou => div()
            .flex_none()
            .px(px(6.))
            .py(px(1.))
            .rounded(px(4.))
            .bg(with_alpha(t.yellow, 0x26))
            .text_size(text_sz)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.yellow)
            .child(format!("● {}", status.badge()))
            .into_any_element(),
        GraphStatus::Done => {
            div().flex_none().text_size(text_sz).font_weight(FontWeight::MEDIUM).text_color(t.green).child("✓ Done").into_any_element()
        }
        GraphStatus::Failed => {
            div().flex_none().text_size(text_sz).font_weight(FontWeight::SEMIBOLD).text_color(t.red).child("✕ Failed").into_any_element()
        }
        GraphStatus::Waiting => div().flex_none().text_size(text_sz).text_color(t.text_muted).child("⏳ Waiting").into_any_element(),
        GraphStatus::Queued => div().flex_none().text_size(text_sz).text_color(t.text_faint).child("○ Queued").into_any_element(),
    }
}

fn paint_dot(center: Point<Pixels>, r: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(
        fill(Bounds::new(point(center.x - px(r), center.y - px(r)), size(px(2.0 * r), px(2.0 * r))), color).corner_radii(px(r)),
    );
}

fn paint_solid_polyline(pts: &[Point2], map_pt: impl Fn(Point2) -> Point<Pixels>, width: f32, color: Hsla, window: &mut Window) {
    if pts.len() < 2 {
        return;
    }
    let mut builder = PathBuilder::stroke(px(width.max(1.0)));
    builder.move_to(map_pt(pts[0]));
    for &p in &pts[1..] {
        builder.line_to(map_pt(p));
    }
    if let Ok(built) = builder.build() {
        window.paint_path(built, color);
    }
}

/// Paint an animated marching-dash polyline along `pts` using exact arc-length
/// parameterization so dashes glide smoothly across rounded corners.
#[allow(clippy::too_many_arguments)] // why: self-contained low-level canvas stroke primitive
fn paint_dashed_polyline(
    pts: &[Point2],
    map_pt: impl Fn(Point2) -> Point<Pixels>,
    width: f32,
    dash_len: f32,
    gap_len: f32,
    phase: f32,
    color: Hsla,
    window: &mut Window,
) {
    if pts.len() < 2 {
        return;
    }
    let dash = dash_len.max(3.0);
    let gap = gap_len.max(2.0);
    let period = dash + gap;

    // Precompute cumulative screen-space arc lengths.
    let screen: Vec<Point<Pixels>> = pts.iter().map(|&p| map_pt(p)).collect();
    let mut cum: Vec<f32> = Vec::with_capacity(screen.len());
    cum.push(0.0);
    for w in screen.windows(2) {
        let dx = f32::from(w[1].x - w[0].x);
        let dy = f32::from(w[1].y - w[0].y);
        cum.push(cum.last().copied().unwrap_or(0.0) + (dx * dx + dy * dy).sqrt());
    }
    let total = *cum.last().unwrap_or(&0.0);
    if !total.is_finite() || total < 1.0 {
        return;
    }

    let sample_at = |dist: f32| -> Point<Pixels> {
        let d = dist.clamp(0.0, total);
        let idx = cum.partition_point(|&c| c < d).saturating_sub(1).min(screen.len() - 2);
        let seg_start = cum[idx];
        let seg_len = (cum[idx + 1] - seg_start).max(1e-4);
        let t = ((d - seg_start) / seg_len).clamp(0.0, 1.0);
        let a = screen[idx];
        let b = screen[idx + 1];
        point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
    };

    let offset = phase.rem_euclid(period);
    let mut cursor = offset - period;
    let mut builder = PathBuilder::stroke(px(width.max(1.0)));
    let mut drew = false;

    while cursor < total {
        let seg_a = cursor.max(0.0);
        let seg_b = (cursor + dash).min(total);
        if seg_b - seg_a >= 0.75 {
            drew = true;
            builder.move_to(sample_at(seg_a));
            // Emit intermediate polyline vertices falling inside (seg_a, seg_b) so corners stay smooth!
            let start_v = cum.partition_point(|&c| c <= seg_a);
            for (v_idx, &v_dist) in cum.iter().enumerate().skip(start_v) {
                if v_dist >= seg_b {
                    break;
                }
                builder.line_to(screen[v_idx]);
            }
            builder.line_to(sample_at(seg_b));
        }
        cursor += period;
    }

    if drew && let Ok(built) = builder.build() {
        window.paint_path(built, color);
    }
}

/// Pick which subagent name (if any) [`AgentGraphView`] should watch for live
/// tool streaming, scoping custom flows to the active [`crate::agents::RunView`]
/// so prior runs' workers are never attached to an unstarted node.
fn watched_worker_for(session: &AgentSession, selected: Option<&SelectedItem>) -> Option<String> {
    let scoped: Vec<&dove_agents::Subagent> = match session.flow().filter(|f| f.is_custom()) {
        Some(fv) => graph_layout::subagents_for_run(session.subagents(), fv.run.as_ref()),
        None => session.subagents().iter().collect(),
    };
    match selected {
        Some(SelectedItem::Node(id)) => {
            let matches_node =
                |sub: &&dove_agents::Subagent| format!("agent-{}", sub.id) == *id || sub.node.as_deref() == Some(id.as_str());
            scoped
                .iter()
                .rev()
                .find(|sub| matches_node(sub) && matches!(sub.status, dove_agents::Status::Working | dove_agents::Status::NeedsYou))
                .or_else(|| scoped.iter().rev().find(|sub| matches_node(sub)))
                .map(|sub| sub.name.clone())
        }
        Some(SelectedItem::Talk(_)) => None,
        None => scoped
            .iter()
            .rev()
            .find(|sub| matches!(sub.status, dove_agents::Status::NeedsYou))
            .or_else(|| scoped.iter().rev().find(|sub| matches!(sub.status, dove_agents::Status::Working | dove_agents::Status::Starting)))
            .or_else(|| scoped.last())
            .map(|sub| sub.name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_agents::{ChosenBy, Event, FlowEvent, NodeState, RunOutcome, Status, Subagent, Usage};

    use super::*;

    fn sub(name: &str, node: &str, status: Status) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.to_owned(),
            task: "work".into(),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: None,
            node: Some(node.into()),
            isolated: false,
            ran_ms: None,
        }
    }

    #[test]
    fn watched_worker_scopes_custom_flow_to_active_run() {
        let mut s = crate::agents::tests::session_in("/work/demo");
        crate::agents::tests::apply(
            &mut s,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "custom".into(),
                    name: "Custom".into(),
                    rev: 1,
                    chosen_by: ChosenBy::Project,
                    file: "".into(),
                }),
                Event::Flow(FlowEvent::RunStarted { run: "r1".into(), trigger: "t".into(), at: 10, budget_usd: None }),
                Event::Flow(FlowEvent::Copy { run: "r1".into(), node: "coder".into(), agent: "Coder".into(), state: NodeState::Done }),
                Event::Subagents(vec![sub("Coder", "coder", Status::Done)]),
                Event::Flow(FlowEvent::RunFinished {
                    run: "r1".into(),
                    outcome: RunOutcome::Success,
                    cost_usd: 0.0,
                    duration_ms: 100,
                    files: None,
                }),
            ],
        );
        assert_eq!(watched_worker_for(&s, Some(&SelectedItem::Node("coder".into()))).as_deref(), Some("Coder"));

        // Run #2 starts: unstarted node and auto-follow must NOT fall back to Run #1's Coder.
        crate::agents::tests::apply(
            &mut s,
            vec![Event::Flow(FlowEvent::RunStarted { run: "r2".into(), trigger: "t".into(), at: 20, budget_usd: None })],
        );
        assert_eq!(watched_worker_for(&s, Some(&SelectedItem::Node("coder".into()))), None);
        assert_eq!(watched_worker_for(&s, None), None);

        // Once Run #2 spawns Coder-2, watcher attaches to Coder-2 only.
        crate::agents::tests::apply(
            &mut s,
            vec![
                Event::Flow(FlowEvent::Copy { run: "r2".into(), node: "coder".into(), agent: "Coder-2".into(), state: NodeState::Running }),
                Event::Subagents(vec![sub("Coder", "coder", Status::Done), sub("Coder-2", "coder", Status::Working)]),
            ],
        );
        assert_eq!(watched_worker_for(&s, Some(&SelectedItem::Node("coder".into()))).as_deref(), Some("Coder-2"));
        assert_eq!(watched_worker_for(&s, None).as_deref(), Some("Coder-2"));
    }
}
