//! The snap guides shown while the desktop dock is dragged
//! (`design/dove-desktop-dock-drag-snap.png`, frame 19034): a transparent,
//! click-through window over the work area of the monitor under the
//! pointer, drawing the dashed guide, its eight snap points (the one the
//! dock would land on lit), a glow along the edge it is near, a ghost of
//! where it would land (vertical at the side edges), a chip with the
//! position and what it snaps to, and the legend of the rules.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::snap::SnapPoint;
use crate::theme::tokens;

/// What the guides show, in the overlay's logical pixels (its origin is
/// the work area's corner).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayState {
    /// The dashed guide: the work area inside the dock's margin.
    pub guide: Bounds<Pixels>,
    /// Where the dock would land, and on which snap point (none: free).
    pub ghost: Bounds<Pixels>,
    pub point: Option<SnapPoint>,
    /// Whether snapping is on (off: no snap points, no glow).
    pub snap: bool,
    /// The dragged bar, for the chip under it.
    pub bar: Bounds<Pixels>,
    /// The landing spot's centre, as the chip prints it.
    pub at: (i32, i32),
    pub label: &'static str,
    /// The scale of the dock (its size setting).
    pub factor: f32,
}

pub struct SnapOverlay {
    state: OverlayState,
}

/// The glow along an edge the dock snaps to: this wide, fading inward.
const ZONE: f32 = 120.;
const ANCHOR: f32 = 8.;
const ANCHOR_LIT: f32 = 14.;

impl SnapOverlay {
    pub fn new() -> Self {
        Self {
            state: OverlayState::default(),
        }
    }

    pub fn set_state(&mut self, state: OverlayState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }
}

impl Render for SnapOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::transparent_root(window, cx);
        let t = tokens(cx);
        let state = &self.state;
        let size = window.viewport_size();
        let lit = t.accent;
        let dot = t.text.opacity(0.533);
        let fill = Hsla { a: 0.9, ..t.window_bg };
        let mut root = div().size_full().relative();

        // The glow along the edges the landing spot touches.
        if let Some(point) = state.point.filter(|_| state.snap) {
            let (fx, fy) = point.fractions();
            let band = |angle: f32| linear_gradient(angle, linear_color_stop(lit.opacity(0.), 0.), linear_color_stop(lit.opacity(0.18), 1.));
            if fx == 1. {
                root = root.child(div().absolute().top_0().bottom_0().right_0().w(px(ZONE)).bg(band(90.)));
            } else if fx == 0. {
                root = root.child(div().absolute().top_0().bottom_0().left_0().w(px(ZONE)).bg(band(270.)));
            }
            if fy == 1. && !point.is_vertical() {
                root = root.child(div().absolute().left_0().right_0().bottom_0().h(px(ZONE)).bg(band(180.)));
            } else if fy == 0. {
                root = root.child(div().absolute().left_0().right_0().top_0().h(px(ZONE)).bg(band(0.)));
            }
        }

        // The guide and its snap points.
        if state.snap {
            let guide = state.guide;
            root = root.child(
                div()
                    .absolute()
                    .left(guide.origin.x)
                    .top(guide.origin.y)
                    .w(guide.size.width)
                    .h(guide.size.height)
                    .border_1()
                    .border_dashed()
                    .border_color(t.text.opacity(0.333)),
            );
            let corner = |x: f32, y: f32| point(guide.origin.x + guide.size.width * x, guide.origin.y + guide.size.height * y);
            for snap_point in SnapPoint::ALL {
                let (fx, fy) = snap_point.fractions();
                let center = corner(fx, fy);
                let on = state.point == Some(snap_point);
                let diameter = if on { ANCHOR_LIT } else { ANCHOR };
                root = root.child(
                    div()
                        .absolute()
                        .left(center.x - px(diameter / 2.))
                        .top(center.y - px(diameter / 2.))
                        .size(px(diameter))
                        .rounded_full()
                        .when(on, |anchor| {
                            anchor.bg(lit).border_2().border_color(t.text).shadow(vec![BoxShadow {
                                color: lit.opacity(0.6),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(12.),
                                spread_radius: px(0.),
                                inset: false,
                            }])
                        })
                        .when(!on, |anchor| anchor.bg(dot)),
                );
            }
        }

        // The ghost of where it lands.
        let ghost = state.ghost;
        root = root.child(
            div()
                .absolute()
                .left(ghost.origin.x)
                .top(ghost.origin.y)
                .w(ghost.size.width)
                .h(ghost.size.height)
                .rounded(px(22. * state.factor))
                .bg(lit.opacity(0.12))
                .border(px(1.5))
                .border_dashed()
                .border_color(lit),
        );

        // The chip under the dragged bar: the landing spot and its name.
        let chip_x = (state.bar.origin.x + px(70. * state.factor)).min(size.width - px(260.)).max(px(0.));
        let below = state.bar.origin.y + state.bar.size.height + px(22.);
        let chip_y = if below + px(28.) > size.height { state.bar.origin.y - px(50.) } else { below };
        root = root.child(
            h_flex()
                .absolute()
                .left(chip_x)
                .top(chip_y)
                .gap(px(8.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(9.))
                .bg(fill)
                .border_1()
                .border_color(t.glass_border)
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text)
                        .whitespace_nowrap()
                        .child(format!("x {}  y {}", state.at.0, state.at.1)),
                )
                .child(Icon::new(IconName::ArrowRight).size(px(12.)).text_color(t.text_muted))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(lit)
                        .whitespace_nowrap()
                        .child(state.label),
                ),
        );

        // The legend of the rules, bottom left.
        let item = |marker: AnyElement, text: &'static str| {
            h_flex()
                .gap(px(6.))
                .child(marker)
                .child(div().text_size(px(12.)).text_color(t.text).whitespace_nowrap().child(text))
        };
        let swatch = |color: Hsla| div().size(px(8.)).rounded_full().bg(color).into_any_element();
        let icon = |name: IconName| Icon::new(name).size(px(13.)).text_color(t.text_secondary).into_any_element();
        root.child(
            h_flex()
                .absolute()
                .left(px(40.))
                .bottom(px(40.))
                .gap(px(14.))
                .px(px(14.))
                .py(px(8.))
                .rounded(px(12.))
                .bg(Hsla { a: 0.8, ..t.window_bg })
                .border_1()
                .border_color(t.border_strong)
                .when(state.snap, |legend| {
                    legend
                        .child(item(swatch(dot), "8 snap points: corners and edge centres"))
                        .child(item(swatch(lit), "magnet within 48 px, 16 px margin"))
                        .child(item(icon(IconName::Columns2), "left / right edges turn it vertical"))
                })
                .when(!state.snap, |legend| legend.child(item(swatch(dot), "snapping is off: it stays where you drop it")))
                .child(item(icon(IconName::Monitor), "remembers position per monitor")),
        )
    }
}
