//! Painting the canvas's own layer: the grid, every wire (cream runs next
//! with arrow ports, clay hands work to, blue results with ring ports,
//! violet dashed can talk with diamonds), the retry arcs, the ghost wire of
//! a connect drag, the marquee, and the ports on top of the cards. All in
//! one `canvas()` paint per layer, from geometry computed in the frame.

use gpui_kit::*;

use dove_flow::ports::{PortDir, PortType};

use super::geometry::{self, Pos, Viewport, WirePath};
use crate::theme::FlowTokens;

/// A wire ready to paint, in world units.
#[derive(Clone, Debug)]
pub struct WireShape {
    pub path: WirePath,
    pub ty: PortType,
    pub dashed: bool,
    /// Dotted (a retry back-edge).
    pub dotted: bool,
    pub selected: bool,
    pub problem: bool,
    /// Faded (a connect drag shows compatible things only; a wire lifted off).
    pub faded: bool,
    /// A run hasn't reached its end yet: grey.
    pub pending: bool,
}

/// A port ready to paint, in world units.
#[derive(Clone, Copy, Debug)]
pub struct PortShape {
    pub at: Pos,
    pub ty: PortType,
    pub dir: PortDir,
    /// Filled in (hovered, or a compatible target under the pointer).
    pub lit: bool,
    pub dimmed: bool,
}

pub fn wire_color(ty: PortType, f: &FlowTokens) -> Hsla {
    match ty {
        PortType::Exec => f.exec,
        PortType::Work | PortType::Delegate | PortType::Task => f.delegate,
        PortType::Data => f.data,
        PortType::Talk => f.talk,
    }
}

fn at(origin: Point<Pixels>, view: &Viewport, p: Pos) -> Point<Pixels> {
    let s = view.to_screen(p);
    point(origin.x + px(s[0]), origin.y + px(s[1]))
}

/// The grid: a line every 24 world px, stronger every fifth; minor lines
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

pub fn paint_wire(wire: &WireShape, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, danger: Hsla, window: &mut Window) {
    let z = view.zoom;
    let width = wire_width(z);
    let mut color = if wire.pending { f.queued } else { wire_color(wire.ty, f) };
    if wire.dotted {
        color = color.opacity(0.72);
    }
    if wire.faded {
        color = color.opacity(color.a * 0.25);
    }
    if wire.selected || wire.problem {
        let halo = if wire.problem { danger } else { f.selection };
        stroke(&wire.path, origin, view, width + 5. * z.max(0.5), None, halo.opacity(0.35), window);
    }
    let dash = if wire.dotted {
        Some([3. * z.max(0.5), 4. * z.max(0.5)])
    } else if wire.dashed {
        Some([5. * z.max(0.5), 4. * z.max(0.5)])
    } else {
        None
    };
    stroke(&wire.path, origin, view, width, dash, color, window);
}

/// The ghost wire of a connect drag, `from` an output (or `to` an input when
/// dragging backwards) to the pointer.
pub fn paint_ghost(path: &WirePath, ty: PortType, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, window: &mut Window) {
    let color = wire_color(ty, f).opacity(0.85);
    let dash = (ty == PortType::Talk).then_some([5. * view.zoom, 4. * view.zoom]);
    stroke(path, origin, view, wire_width(view.zoom), dash, color, window);
}

pub fn paint_marquee(rect: geometry::Rect, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, window: &mut Window) {
    let a = at(origin, view, [rect.x, rect.y]);
    let b = at(origin, view, [rect.right(), rect.bottom()]);
    let bounds = Bounds::from_corners(a, b);
    window.paint_quad(quad(bounds, px(2.), f.marquee_fill, px(1.), f.selection.opacity(0.8), BorderStyle::Solid));
}

/// A port on a card's edge: an arrow for exec, a ring for work and
/// results, a diamond for can talk.
pub fn paint_port(port: &PortShape, origin: Point<Pixels>, view: &Viewport, f: &FlowTokens, window: &mut Window) {
    let z = view.zoom;
    let c = at(origin, view, port.at);
    let mut color = wire_color(port.ty, f);
    if port.dimmed {
        color = color.opacity(0.3);
    }
    match port.ty {
        PortType::Exec => {
            // A filled arrow pointing right, straddling the card edge.
            let len = geometry::TRIANGLE_LEN * z * if port.lit { 1.25 } else { 1. };
            let half = geometry::TRIANGLE_HALF * z * if port.lit { 1.25 } else { 1. };
            let back = c.x - px(len / 2.);
            let mut path = PathBuilder::fill();
            path.move_to(point(back, c.y - px(half)));
            path.line_to(point(back + px(len), c.y));
            path.line_to(point(back, c.y + px(half)));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
        PortType::Talk => {
            let r = geometry::DIAMOND * z * if port.lit { 1.2 } else { 1. };
            let corners = [point(c.x, c.y - px(r)), point(c.x + px(r), c.y), point(c.x, c.y + px(r)), point(c.x - px(r), c.y)];
            let mut inside = PathBuilder::fill();
            inside.move_to(corners[0]);
            for corner in &corners[1..] {
                inside.line_to(*corner);
            }
            inside.close();
            if let Ok(path) = inside.build() {
                window.paint_path(path, if port.lit { color } else { f.port_fill });
            }
            let mut outline = PathBuilder::stroke(px((1.5 * z).max(1.)));
            outline.move_to(corners[0]);
            for corner in &corners[1..] {
                outline.line_to(*corner);
            }
            outline.close();
            if let Ok(path) = outline.build() {
                window.paint_path(path, color);
            }
        }
        _ => {
            let r = geometry::PORT_R * z * if port.lit { 1.25 } else { 1. };
            let bounds = Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r)));
            let inside = if port.lit { color } else { f.port_fill };
            window.paint_quad(quad(bounds, px(r), inside, px((1.5 * z).max(1.)), color, BorderStyle::Solid));
        }
    }
}
