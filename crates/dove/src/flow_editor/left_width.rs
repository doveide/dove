//! The left panel's width: dragged by its right edge, like the Agents
//! board's task column, and remembered in `state.json` for every flow. The
//! width asked for is kept as it is; what's drawn ([`clamp_left_width`])
//! also leaves the canvas room in the window as it is now.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    FlowEditor, Session,
    ui::{RAIL_W, RIGHT_W},
};
use crate::{narrow::Fit, theme::tokens};

/// The panel's width until it is dragged.
const LEFT_W: f32 = 260.;
/// The narrowest it can be dragged: its three tabs still fit in a row.
const LEFT_MIN_W: f32 = 240.;
/// What the canvas keeps while the panel grows: its bottom pills still fit.
const CANVAS_MIN_W: f32 = 420.;
/// The invisible strip along the edge that takes the pointer.
const GRIP: f32 = 7.;
/// The blue bar shown while the edge is hovered or dragged.
const EDGE_LIT: f32 = 3.;

/// The left panel's edge being dragged.
#[derive(Clone)]
struct ResizeLeft;

impl Render for ResizeLeft {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// `desired`, kept so the panel and the canvas both stay usable in the
/// `room` they share. A window too narrow for both still shows the panel at
/// its default width.
fn clamp_left_width(desired: f32, room: f32) -> f32 {
    let desired = if desired.is_finite() { desired } else { LEFT_W };
    desired.round().clamp(LEFT_MIN_W, (room - CANVAS_MIN_W).max(LEFT_W))
}

/// What the left panel and the canvas share in a window this wide. In a
/// narrow one they sit beside the rail, and the right panel (`details`) only
/// shows for a selection or a try.
fn left_room(window_width: Pixels, details: bool) -> f32 {
    let width = f32::from(window_width);
    if Fit::for_width(window_width).sidebar_rail { width - RAIL_W - 1. - if details { RIGHT_W } else { 0. } } else { width - RIGHT_W - 2. }
}

/// The left panel's width and its edge.
pub(super) struct LeftWidth {
    width: f32,
    /// What `state.json` has (`None`: the default).
    saved: Option<f32>,
    /// Whether the pointer is over the edge.
    hovered: bool,
    dragging: bool,
    /// Where the drag is, down the edge.
    drag_y: Option<Pixels>,
}

impl LeftWidth {
    /// The width last left, in any window.
    pub(super) fn load() -> Self {
        let saved = crate::settings::state::read(|stored| stored.flow_left_width);
        Self { width: saved.unwrap_or(LEFT_W), saved, hovered: false, dragging: false, drag_y: None }
    }

    pub(super) fn dragging(&self) -> bool {
        self.dragging
    }

    /// The drag ended: keep the width it left.
    pub(super) fn finish(&mut self) {
        self.hovered = false;
        self.dragging = false;
        self.drag_y = None;
        let now = ((self.width - LEFT_W).abs() >= 0.5).then_some(self.width);
        if now != self.saved {
            self.saved = now;
            crate::settings::state::update(|stored| stored.flow_left_width = now);
        }
    }
}

impl FlowEditor {
    /// The left panel's width in `window` as it is now.
    pub(super) fn left_width(&self, session: &Session, window: &Window, cx: &App) -> f32 {
        clamp_left_width(self.left_width.width, left_room(window.viewport_size().width, Self::details_shown(session, cx)))
    }

    /// Whether a narrow window's right panel is open: something is selected,
    /// or the flow is being tried.
    pub(super) fn details_shown(session: &Session, cx: &App) -> bool {
        !session.doc.read(cx).selection().is_empty() || session.trying.is_some()
    }

    /// Let the left panel's edge be dragged in `area`, whose left side the
    /// panel sits at. Drawn after the canvas, which would take the half of
    /// the strip that is over it.
    pub(super) fn with_left_edge(&self, area: Div, width: f32, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let dragging = self.left_width.dragging;
        let on_blue = if t.dark { t.mark_bg } else { t.on_primary };
        let editor = cx.weak_entity();
        area.on_drag_move::<ResizeLeft>(cx.listener(|this, event: &DragMoveEvent<ResizeLeft>, window, cx| {
            let Some(session) = this.session.as_ref() else { return };
            let room = left_room(window.viewport_size().width, Self::details_shown(session, cx));
            let bounds = event.bounds;
            let at = event.event.position;
            this.left_width.width = clamp_left_width(f32::from(at.x - bounds.left()), room);
            this.left_width.dragging = true;
            this.left_width.drag_y = Some((at.y - bounds.top()).max(px(12.)).min((bounds.size.height - px(32.)).max(px(12.))));
            cx.notify();
        }))
        .on_drop(cx.listener(|this, _: &ResizeLeft, _, cx| {
            this.left_width.finish();
            cx.notify();
        }))
        .when(self.left_width.hovered || dragging, |area| {
            area.child(div().absolute().top_0().bottom_0().left(px(width - 1.)).w(px(EDGE_LIT)).bg(t.blue))
        })
        .when_some(self.left_width.drag_y.filter(|_| dragging), |area, y| {
            area.child(
                div().absolute().top((y - px(10.)).max(px(8.))).left_0().w(px(width - 14.)).flex().justify_end().child(
                    div()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(t.blue)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(on_blue)
                        .whitespace_nowrap()
                        .child(format!("Panel · {} px", width.round() as i32)),
                ),
            )
        })
        .child(
            div()
                .id("flow-left-resize-edge")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(width - 3.))
                .w(px(GRIP))
                .cursor_col_resize()
                .occlude()
                .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                    if this.left_width.hovered != *inside {
                        this.left_width.hovered = *inside;
                        cx.notify();
                    }
                }))
                .when(!dragging, |edge| edge.tooltip(|window, cx| Tooltip::new("Drag to resize · double-click to reset").build(window, cx)))
                .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                    if event.click_count() == 2 {
                        cx.stop_propagation();
                        this.left_width.width = LEFT_W;
                        this.left_width.finish();
                        cx.notify();
                    }
                }))
                .on_drag(ResizeLeft, move |drag, _, _, cx| {
                    cx.stop_propagation();
                    let _ = editor.update(cx, |this, cx| {
                        this.left_width.dragging = true;
                        cx.notify();
                    });
                    cx.new(|_| drag.clone())
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn the_left_panel_and_the_canvas_both_keep_usable_room() {
        assert_eq!(clamp_left_width(LEFT_W, 1118.), LEFT_W);
        assert_eq!(clamp_left_width(400.4, 1118.), 400.);
        assert_eq!(clamp_left_width(10., 1118.), LEFT_MIN_W);
        assert_eq!(clamp_left_width(5000., 1118.), 1118. - CANVAS_MIN_W);
        // Too narrow for both: up to the default width, as before it could be dragged.
        assert_eq!(clamp_left_width(500., 363.), LEFT_W);
        assert_eq!(clamp_left_width(240., 0.), LEFT_MIN_W);
    }

    #[test]
    fn a_broken_stored_width_is_drawn_at_a_usable_one() {
        for broken in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(clamp_left_width(broken, 1118.), LEFT_W);
        }
        assert_eq!(clamp_left_width(-300., 1118.), LEFT_MIN_W);
        assert_eq!(clamp_left_width(f32::MAX, 1118.), 1118. - CANVAS_MIN_W);
    }

    #[test]
    fn the_room_leaves_out_the_right_panel_and_the_rail() {
        assert_eq!(left_room(px(1440.), false), 1118.);
        assert_eq!(left_room(px(1440.), true), 1118., "the right panel always shows in a wide window");
        assert_eq!(left_room(px(1000.), false), 963.);
        assert_eq!(left_room(px(1000.), true), 643.);
    }

    struct Host(Entity<FlowEditor>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// In a child process with a `DOVE_HOME` of its own: the width is kept
    /// in dove's state.
    #[test]
    fn dragging_the_left_panels_edge_resizes_it_and_the_width_is_kept() {
        const CHILD: &str = "DOVE_FLOW_LEFT_WIDTH_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("dove-flow-left-width-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let name = "flow_editor::left_width::tests::dragging_the_left_panels_edge_resizes_it_and_the_width_is_kept";
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        }

        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::agents::AgentStore::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds { origin: Point::default(), size: size(px(1440.), px(900.)) })),
                ..WindowOptions::default()
            };
            cx.open_window(options, |window, cx| {
                let editor = cx.new(|cx| FlowEditor::new(window, cx));
                cx.new(|_| Host(editor))
            })
            .expect("the test platform opens windows")
        });
        let editor = window.read_with(&cx, |host, _| host.0.clone()).unwrap();
        let mut cx = gpui_test::VisualTestContext::from_window(window.into(), &cx);
        let open = |cx: &mut gpui_test::VisualTestContext| {
            let flow = dove_flow::templates::template("blank").expect("the blank template");
            cx.update(|window, cx| editor.update(cx, |editor, cx| editor.open(flow, None, None, window, cx)));
            cx.run_until_parked();
        };
        let width = |cx: &mut gpui_test::VisualTestContext| {
            cx.update(|window, cx| {
                let editor = editor.read(cx);
                editor.left_width(editor.session.as_ref().expect("a flow is open"), window, cx)
            })
        };
        let stored = || crate::settings::state::read(|stored| stored.flow_left_width);
        let drag = |cx: &mut gpui_test::VisualTestContext, from: f32, to: f32| {
            let none = Modifiers::default();
            cx.simulate_mouse_move(point(px(from), px(400.)), None, none);
            cx.simulate_mouse_down(point(px(from), px(400.)), MouseButton::Left, none);
            cx.simulate_mouse_move(point(px((from + to) / 2.), px(400.)), Some(MouseButton::Left), none);
            cx.simulate_mouse_move(point(px(to), px(400.)), Some(MouseButton::Left), none);
            cx.simulate_mouse_up(point(px(to), px(400.)), MouseButton::Left, none);
            cx.run_until_parked();
        };

        open(&mut cx);
        assert_eq!(width(&mut cx), LEFT_W);

        // By the half of the strip over the canvas.
        drag(&mut cx, LEFT_W + 2., 420.);
        assert_eq!(width(&mut cx), 420.);
        assert_eq!(stored(), Some(420.));

        // The next flow, and an editor made after a restart.
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.close(window, cx)));
        open(&mut cx);
        assert_eq!(width(&mut cx), 420.);
        assert_eq!(LeftWidth::load().width, 420.);

        drag(&mut cx, 420., 1300.);
        assert_eq!(width(&mut cx), 1118. - CANVAS_MIN_W, "the canvas keeps its room");
        drag(&mut cx, 1118. - CANVAS_MIN_W, 20.);
        assert_eq!(width(&mut cx), LEFT_MIN_W);

        let edge = point(px(LEFT_MIN_W), px(400.));
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent { position: edge, button: MouseButton::Left, click_count, ..Default::default() });
            cx.simulate_event(MouseUpEvent { position: edge, button: MouseButton::Left, click_count, ..Default::default() });
        }
        assert_eq!(width(&mut cx), LEFT_W, "a double-click goes back to the default");
        assert_eq!(stored(), None);
    }
}
