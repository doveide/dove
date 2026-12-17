//! Painting the canvas's own layers: the grid, every wire (light "then",
//! green yes, red no, data in its pin's colour, dashed grey "can ask",
//! dashed purple for what Build with AI added), reroute dots, the ghost
//! wire of a drag, the marquee, an AI-added node's dashed outline, and the
//! pins on top of the cards (the play triangle, a dot, a ring). All in one
//! `canvas()` paint per layer, from geometry computed in the frame.

use gpui_kit::*;

use super::geometry::{self, Pin, Pos, Rect, Viewport, WireLook, WirePath};
use super::node_card::pin_color;
use crate::theme::FlowTokens;

/// A wire ready to paint, in world units.
#[derive(Clone, Debug)]
pub struct WireShape {
    pub path: WirePath,
    pub look: WireLook,
    /// Added by Build with AI and not kept yet: dashed purple.
    pub ai: bool,
    pub selected: bool,
    /// A problem's halo: red for an error, the warning colour for a warning.
    pub problem: Option<Hsla>,
    /// Faded (a drag shows what fits only; a run hasn't got there).
    pub faded: bool,
    /// Lit red (a replay's loop going back).
    pub alarm: bool,
    pub dots: Vec<Pos>,
}

/// A pin ready to paint, in world units.
#[derive(Clone, Copy, Debug)]
pub struct PortShape {
    pub at: Pos,
    pub pin: Pin,
    /// Hovered, or a target that fits under the pointer.
    pub lit: bool,
    pub dimmed: bool,
}

pub fn look_color(look: WireLook, f: &FlowTokens) -> Hsla {
    match look {
        WireLook::Then => f.exec,
        WireLook::Yes => f.wire_yes,
        WireLook::No => f.wire_no,
        WireLook::Data(ty) => pin_color(ty, f),
        WireLook::Ask => f.ask,
        WireLook::Talk => f.talk,
    }
}

fn at(origin: Point<Pixels>, view: &Viewport, p: Pos) -> Point<Pixels> {
    let s = view.to_screen(p);
    point(origin.x + px(s[0]), origin.y + px(s[1]))
}

/// The grid: a line every 40 world px, stronger every fifth; minor lines
/// drop out when they'd be closer than 8 screen px.
pub fn paint_grid(bounds: Bounds<Pixels>, view: &Viewport, f: &FlowTokens, window: &mut Window) {
    let extent = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
    let visible = view.visible(extent);
    let step = geometry::GRID;
    let minor = step * view.zoom >= 8.;
    let first_x = (visible.x / step).floor() as i32;
    let last_x = (visible.right() / step).ceil() as i32;
    let first_y = (visible.y / step).floor() as i32;
    let last_y = (visible.bottom() / step).ceil() as i32;
    let thickness = px(1.);
    for ix in first_x..=last_x {
        let major = ix.rem_euclid(geometry::GRID_MAJOR) == 0;
        if !major && !minor {
            continue;
        }
        let x = bounds.origin.x + px(view.to_screen([ix as f32 * step, 0.])[0]).round();
        let color = if major { f.grid_major } else { f.grid_minor };
        window.paint_quad(fill(Bounds::new(point(x, bounds.origin.y), size(thickness, bounds.size.height)), color));
    }
    for iy in first_y..=last_y {
        let major = iy.rem_euclid(geometry::GRID_MAJOR) == 0;
        if !major && !minor {
            continue;
        }
        let y = bounds.origin.y + px(view.to_screen([0., iy as f32 * step])[1]).round();
        let color = if major { f.grid_major } else { f.grid_minor };
        window.paint_quad(fill(Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, thickness)), color));
    }
}

fn stroke(path: &WirePath, origin: Point<Pixels>, view: &Viewport, width: f32, dash: Option<[f32; 2]>, color: Hsla, window: &mut Window) {
    let mut builder = PathBuilder::stroke(px(width));
    if let Some([on, off]) = dash {
        builder = builder.dash_array(&[px(on), px(off)]);
    }
    let Some(first) = path.segments.first() else { return };
    builder.move_to(at(origin, view, first[0]));
    for segment in &path.segments {
        builder.cubic_bezier_to(at(origin, view, segment[3]), at(origin, view, segment[1]), at(origin, view, segment[2]));
    }
    if let Ok(built) = builder.build() {
        window.paint_path(built, color);
    }
}

/// Wire width at a zoom: 2px at 100 %, never under 1px.
pub fn wire_width(zoom: f32) -> f32 {
    (2. * zoom).max(1.)
}

fn dash(zoom: f32) -> [f32; 2] {
    [4. * zoom.max(0.5), 5. * zoom.max(0.5)]
}

pub fn paint_wire(wire: &WireShape, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, danger: Hsla, window: &mut Window) {
    let z = view.zoom;
    let width = wire_width(z);
    let mut color = if wire.ai {
        f.ai
    } else if wire.alarm {
        danger
    } else {
        look_color(wire.look, f)
    };
    if wire.faded {
        color = color.opacity(color.a * 0.3);
    }
    if wire.selected || wire.problem.is_some() {
        let halo = wire.problem.unwrap_or(f.selection);
        stroke(&wire.path, origin, view, width + 5. * z.max(0.5), None, halo.opacity(0.35), window);
    }
    let dashed = (wire.ai || matches!(wire.look, WireLook::Ask | WireLook::Talk)).then(|| dash(z));
    stroke(&wire.path, origin, view, width, dashed, color, window);
    for dot in &wire.dots {
        let c = at(origin, view, *dot);
        let r = geometry::DOT_R * z;
        window.paint_quad(fill(Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r))), color).corner_radii(px(r)));
    }
}

/// The ghost wire of a drag; `dashed` while the search of what takes it is
/// open (and always for "can ask").
pub fn paint_ghost(
    path: &WirePath,
    look: WireLook,
    dashed: bool,
    origin: Point<Pixels>,
    view: &Viewport,
    f: &FlowTokens,
    window: &mut Window,
) {
    let color = look_color(look, f).opacity(0.85);
    let dashed = (dashed || matches!(look, WireLook::Ask | WireLook::Talk)).then(|| dash(view.zoom));
    stroke(path, origin, view, wire_width(view.zoom), dashed, color, window);
}

/// A wire the drag would make that doesn't fit: red, dashed.
pub fn paint_refused(path: &WirePath, origin: Point<Pixels>, view: &Viewport, danger: Hsla, window: &mut Window) {
    stroke(path, origin, view, wire_width(view.zoom), Some(dash(view.zoom)), danger, window);
}

pub fn paint_marquee(rect: Rect, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, window: &mut Window) {
    let a = at(origin, view, [rect.x, rect.y]);
    let b = at(origin, view, [rect.right(), rect.bottom()]);
    let bounds = Bounds::from_corners(a, b);
    window.paint_quad(quad(bounds, px(2.), f.marquee_fill, px(1.), f.selection.opacity(0.8), BorderStyle::Dashed));
}

/// A dashed rounded outline around a node (what Build with AI added).
pub fn paint_dashed_outline(rect: Rect, origin: Point<Pixels>, view: &Viewport, color: Hsla, window: &mut Window) {
    let z = view.zoom;
    let r = geometry::RADIUS;
    let corners = [[rect.x, rect.y], [rect.right(), rect.y], [rect.right(), rect.bottom()], [rect.x, rect.bottom()], [rect.x, rect.y]];
    let mut points: Vec<Pos> = vec![[rect.x + r, rect.y]];
    points.extend_from_slice(&corners[1..]);
    points.push([rect.x + r, rect.y]);
    let segments = geometry::rounded(&points, r);
    let path = WirePath { segments, label_at: [0., 0.] };
    stroke(&path, origin, view, (1.5 * z).max(1.), Some(dash(z)), color, window);
}

/// A pin: the play triangle for then / yes / no, a dot for data in its
/// type's colour, a ring for an input that takes anything.
pub fn paint_port(port: &PortShape, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, node_bg: Hsla, window: &mut Window) {
    let z = view.zoom;
    let c = at(origin, view, port.at);
    let grow = if port.lit { 1.3 } else { 1. };
    match port.pin {
        Pin::Exec => {
            let w = geometry::EXEC_W * z * grow;
            let h = geometry::EXEC_H * z * grow;
            let left = c.x - px(w / 2.);
            let mut path = PathBuilder::fill();
            path.move_to(point(left, c.y - px(h / 2.)));
            path.line_to(point(left + px(w), c.y));
            path.line_to(point(left, c.y + px(h / 2.)));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, if port.dimmed { f.exec.opacity(0.3) } else { f.exec });
            }
        }
        Pin::Dot(ty) | Pin::Ring(ty) => {
            let mut color = pin_color(ty, f);
            if port.dimmed {
                color = color.opacity(0.3);
            }
            let r = geometry::DOT / 2. * z;
            let bounds = Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r)));
            let ring = matches!(port.pin, Pin::Ring(_)) && !port.lit;
            let inside = if ring { node_bg } else { color };
            window.paint_quad(quad(bounds, px(r), inside, px(if ring { (1.5 * z).max(1.) } else { 0. }), color, BorderStyle::Solid));
            if port.lit {
                paint_pin_ring(port.at, origin, view, color, window);
            }
        }
        Pin::Ask => {
            if port.lit {
                let r = 8. * z;
                let bounds = Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r)));
                window.paint_quad(quad(bounds, px(r), f.ask.opacity(0.18), px(1.), f.ask, BorderStyle::Solid));
            }
        }
        Pin::Talk => {
            let mut color = f.talk;
            if port.dimmed {
                color = color.opacity(0.3);
            }
            let d = geometry::DIAMOND * z * grow;
            let mut fill_path = PathBuilder::fill();
            fill_path.move_to(point(c.x, c.y - px(d)));
            fill_path.line_to(point(c.x + px(d), c.y));
            fill_path.line_to(point(c.x, c.y + px(d)));
            fill_path.line_to(point(c.x - px(d), c.y));
            fill_path.close();
            if let Ok(path) = fill_path.build() {
                window.paint_path(path, if port.lit { color } else { node_bg });
            }
            let mut stroke_path = PathBuilder::stroke(px((1.5 * z).max(1.)));
            stroke_path.move_to(point(c.x, c.y - px(d)));
            stroke_path.line_to(point(c.x + px(d), c.y));
            stroke_path.line_to(point(c.x, c.y + px(d)));
            stroke_path.line_to(point(c.x - px(d), c.y));
            stroke_path.close();
            if let Ok(path) = stroke_path.build() {
                window.paint_path(path, color);
            }
            if port.lit {
                paint_pin_ring(port.at, origin, view, color, window);
            }
        }
    }
}

/// A ring around a data pin: its own colour when hovered or a drag's target,
/// red where a drag would make a wire that doesn't fit.
pub fn paint_pin_ring(pin: Pos, origin: Point<Pixels>, view: &Viewport, color: Hsla, window: &mut Window) {
    let z = view.zoom;
    let c = at(origin, view, pin);
    let r = geometry::DOT / 2. * z + 4.5 * z;
    let bounds = Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r)));
    window.paint_quad(quad(bounds, px(r), transparent_black(), px((1.5 * z).max(1.)), color, BorderStyle::Solid));
}
