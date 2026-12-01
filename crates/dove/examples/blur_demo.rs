//! Visual check for `backdrop_blur` (the vendored gpui patch, see
//! vendor/README.md): busy, moving content under a draggable glass panel.
//!
//! Drag the big panel. Keys: `b` toggles the blur, up/down change its radius,
//! `[`/`]` resize the panel, `a` pauses the animation. Options:
//! `--maximized`, `--radius <px>`, `--panel <width>x<height>`, `--still`,
//! `--no-pill`.
//!
//! `GPUI_BACKDROP_BLUR_TIMING=1 cargo run --release --example blur_demo`
//! prints the GPU time of the blur passes.

use std::time::Instant;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

struct BlurDemo {
    focus_handle: FocusHandle,
    start: Instant,
    animate: bool,
    blur: bool,
    radius: f32,
    panel_origin: Point<Pixels>,
    panel_size: Size<Pixels>,
    /// Pointer offset into the panel while it is being dragged.
    drag: Option<Point<Pixels>>,
    /// Show the small pill (`--no-pill` hides it).
    pill: bool,
}

const WORDS: &str = "backdrop blur · dual kawase · gaussian · glass · dove · gpui · ";

impl BlurDemo {
    fn new(cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let args: Vec<String> = std::env::args().collect();
        let option = |name: &str| {
            args.iter()
                .position(|arg| arg == name)
                .and_then(|i| args.get(i + 1))
        };
        let radius = option("--radius").and_then(|r| r.parse().ok()).unwrap_or(30.);
        let (width, height) = option("--panel")
            .and_then(|panel| panel.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((520., 340.));
        Self {
            focus_handle,
            start: Instant::now(),
            animate: !args.iter().any(|arg| arg == "--still"),
            blur: true,
            radius,
            panel_origin: point(px(160.), px(140.)),
            panel_size: size(px(width), px(height)),
            drag: None,
            pill: !args.iter().any(|arg| arg == "--no-pill"),
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "b" => self.blur = !self.blur,
            "a" => self.animate = !self.animate,
            "up" => self.radius = (self.radius + 5.).min(200.),
            "down" => self.radius = (self.radius - 5.).max(0.),
            "]" => self.panel_size = size(self.panel_size.width * 1.25, self.panel_size.height * 1.25),
            "[" => self.panel_size = size(self.panel_size.width * 0.8, self.panel_size.height * 0.8),
            _ => return,
        }
        cx.notify();
    }

    /// Coloured stripes that scroll sideways.
    fn stripes(&self, t: f32) -> impl IntoElement {
        let shift = (t * 40.) % 64.;
        div()
            .absolute()
            .top_0()
            .left(px(-shift))
            .size_full()
            .flex()
            .children((0..80).map(|i| {
                let hue = (i as f32 * 0.037 + t * 0.02) % 1.;
                div()
                    .w(px(32.))
                    .h_full()
                    .flex_none()
                    .bg(if i % 2 == 0 { hsla(hue, 0.85, 0.55, 1.) } else { hsla(0., 0., 0.06, 1.) })
            }))
    }

    /// Rows of coloured text drifting the other way.
    fn text_rows(&self, t: f32) -> impl IntoElement {
        let text: String = WORDS.repeat(8);
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(10.))
            .children((0..18).map(move |row| {
                let hue = (row as f32 * 0.11 + 0.05) % 1.;
                let shift = (t * 25. * (1. + row as f32 % 3.)) % 400.;
                div()
                    .ml(px(-shift))
                    .whitespace_nowrap()
                    .text_size(px(if row % 3 == 0 { 34. } else { 22. }))
                    .font_weight(if row % 2 == 0 { FontWeight::BOLD } else { FontWeight::NORMAL })
                    .text_color(hsla(hue, 0.9, 0.8, 1.))
                    .child(text.clone())
            }))
    }

    fn glass(&self, radius: f32) -> Div {
        let panel = div()
            .bg(hsla(0., 0., 1., 0.12))
            .border_1()
            .border_color(hsla(0., 0., 1., 0.35))
            .shadow_lg()
            .text_color(hsla(0., 0., 1., 0.95));
        if self.blur { panel.backdrop_blur(px(radius)) } else { panel }
    }
}

impl Render for BlurDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.animate {
            window.request_animation_frame();
        }
        let t = self.start.elapsed().as_secs_f32();
        let status = format!(
            "backdrop_blur({}px) {}  ·  b: toggle  ↑↓: radius  [ ]: size  a: animation",
            self.radius,
            if self.blur { "on" } else { "off" },
        );

        div()
            .id("root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(hsla(0.65, 0.3, 0.08, 1.))
            .child(self.stripes(t))
            .child(self.text_rows(t))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(grab) = this.drag {
                    this.panel_origin = event.position - grab;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.drag = None),
            )
            // The draggable panel.
            .child(
                self.glass(self.radius)
                    .id("panel")
                    .absolute()
                    .left(self.panel_origin.x)
                    .top(self.panel_origin.y)
                    .w(self.panel_size.width)
                    .h(self.panel_size.height)
                    .rounded(px(28.))
                    .p(px(28.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .cursor_grab()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            this.drag = Some(event.position - this.panel_origin);
                            cx.stop_propagation();
                        }),
                    )
                    .child(div().text_size(px(30.)).font_weight(FontWeight::BOLD).child("Glass"))
                    .child(div().text_size(px(16.)).child(status)),
            )
            // A static pill with a smaller radius, to check corners and
            // several blurs in one frame.
            .when(self.pill, |root| {
                root.child(
                    self.glass(12.)
                        .absolute()
                        .right(px(40.))
                        .bottom(px(40.))
                        .w(px(360.))
                        .h(px(72.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(18.))
                        .child("backdrop_blur(12px), rounded_full"),
                )
            })
    }
}

fn main() {
    gpui_kit::application().run(|cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let maximized = std::env::args().any(|arg| arg == "--maximized");
        cx.open_window(
            WindowOptions {
                window_bounds: Some(if maximized {
                    WindowBounds::Maximized(bounds)
                } else {
                    WindowBounds::Windowed(bounds)
                }),
                titlebar: Some(TitlebarOptions {
                    title: Some("blur_demo".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                let demo = cx.new(BlurDemo::new);
                let focus_handle = demo.read(cx).focus_handle.clone();
                window.defer(cx, move |window, cx| {
                    focus_handle.focus(window, cx);
                    let (size, scale) = (window.viewport_size(), window.scale_factor());
                    let gpu = window.gpu_specs().map(|gpu| gpu.device_name);
                    eprintln!(
                        "blur_demo: {}x{} device px, GPU {}",
                        (f32::from(size.width) * scale).round(),
                        (f32::from(size.height) * scale).round(),
                        gpu.as_deref().unwrap_or("unknown"),
                    );
                });
                demo
            },
        )
        .expect("failed to open the blur demo window");
        cx.activate(true);
    });
}
