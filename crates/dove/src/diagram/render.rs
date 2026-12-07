//! Drawing a laid-out diagram: the canvas of a ```` ```mermaid ```` block in
//! a chat reply. Nodes, frames and lines are painted on one canvas; text is
//! laid over it as absolutely placed labels.

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Diagram,
    layout::{self, Align, Cap, CYLINDER_RY, Frame, FrameKind, Measure, NodeBox, Pt, Rect, SUBROUTINE_INSET, Scene, Text, TextRole, Wire, WireKind, pt, slant},
    parse::{Body, LineStyle, Shape},
};
use crate::theme::{Tokens, with_alpha};

/// The canvas's padding under the card's header; the card pads the sides
/// and the bottom (as the chat's code blocks do).
const PAD_TOP: f32 = 6.;
const PAD_X: f32 = 0.;
const PAD_BOTTOM: f32 = 0.;
/// Node corner radii: the frame's rounded node, a `(round)` node and a
/// `[[subroutine]]`.
const NODE_RADIUS: f32 = 9.;
const ROUND_RADIUS: f32 = 16.;
const SUBROUTINE_RADIUS: f32 = 4.;
const CLUSTER_RADIUS: f32 = 10.;
const BLOCK_RADIUS: f32 = 6.;
const ACTIVATION_RADIUS: f32 = 2.;
/// The chevron's half-height and depth (lucide chevron at 10px: 2.5 x 5).
const CHEVRON: f32 = 2.5;
const CHEVRON_STROKE: f32 = 1.5;
const DASH: f32 = 3.;

/// The diagram's canvas: centred in the available width, scrolling
/// horizontally when wider. The caller draws the card and its header.
pub fn render(diagram: &Diagram, t: &Tokens, cx: &App) -> AnyElement {
    let scene = scene(diagram, t, cx);
    let palette = Palette::new(t);
    let texts: Vec<AnyElement> = scene.texts.iter().map(|text| text_element(text, t)).collect();
    let (width, height) = (scene.width, scene.height);
    let painted = scene.clone();
    let graph = div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(height))
        .child(
            canvas(|_, _, _| {}, move |bounds, _, window, _| paint(&painted, &palette, bounds.origin, window))
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
        .children(texts);
    // A diagram wider than the chat scrolls sideways (shift-wheel, a
    // trackpad's sideways swipe); an up/down wheel goes on to the chat.
    div()
        .id(("mermaid", diagram.0.id))
        .w_full()
        .flex()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .child(
            // As wide as the graph, at least the card: centred when it
            // fits, and its left edge reachable when it doesn't.
            div()
                .flex_none()
                .w(px(width + 2. * PAD_X))
                .min_w_full()
                .flex()
                .justify_center()
                .pt(px(PAD_TOP))
                .px(px(PAD_X))
                .pb(px(PAD_BOTTOM))
                .child(graph),
        )
        .into_any_element()
}

/// The diagram's scene, laid out once per font pair.
fn scene(diagram: &Diagram, t: &Tokens, cx: &App) -> Rc<Scene> {
    let inner = &diagram.0;
    if let Some((mono, ui, scene)) = inner.scene.borrow().as_ref()
        && *mono == t.mono_font
        && *ui == t.ui_font
    {
        return scene.clone();
    }
    let system = cx.text_system();
    let measure = TextMeasure {
        system,
        mono: system.resolve_font(&font(t.mono_font.clone())),
        ui: system.resolve_font(&font(t.ui_font.clone())),
        ui_medium: system.resolve_font(&Font { weight: FontWeight::MEDIUM, ..font(t.ui_font.clone()) }),
    };
    let scene = Rc::new(match &inner.body {
        Body::Flowchart(chart) => layout::flowchart(chart, &measure),
        Body::Sequence(seq) => layout::sequence(seq, &measure),
    });
    *inner.scene.borrow_mut() = Some((t.mono_font.clone(), t.ui_font.clone(), scene.clone()));
    scene
}

/// Text widths from the font's advances.
struct TextMeasure<'a> {
    system: &'a TextSystem,
    mono: FontId,
    ui: FontId,
    ui_medium: FontId,
}

impl Measure for TextMeasure<'_> {
    fn width(&self, text: &str, role: TextRole) -> f32 {
        let font = if role.mono() {
            self.mono
        } else if role.medium() {
            self.ui_medium
        } else {
            self.ui
        };
        let size = role.size();
        text.chars()
            .map(|ch| self.system.advance(font, px(size), ch).map_or(size * 0.6, |advance| f32::from(advance.width)))
            .sum()
    }
}

fn text_element(text: &Text, t: &Tokens) -> AnyElement {
    let role = text.role;
    let color = match role {
        TextRole::NodeTitle => t.code_text,
        TextRole::NodeCaption if text.accent => t.blue,
        TextRole::NodeCaption | TextRole::ClusterTitle | TextRole::BlockLabel => t.text_muted,
        TextRole::EdgeLabel => t.text_faint,
        TextRole::Message | TextRole::Note | TextRole::BlockTag => t.text_secondary,
    };
    let r = text.rect;
    div()
        .absolute()
        .left(px(r.x))
        .top(px(r.y))
        .w(px(r.w))
        .h(px(r.h))
        .flex()
        .items_center()
        .when(text.align == Align::Center, |label| label.justify_center())
        .whitespace_nowrap()
        .font_family(if role.mono() { t.mono_font.clone() } else { t.ui_font.clone() })
        .when(role.medium(), |label| label.font_weight(FontWeight::MEDIUM))
        .text_size(px(role.size()))
        .line_height(px(role.line_height()))
        .text_color(color)
        .child(text.text.clone())
        .into_any_element()
}

/// The token colours the canvas paints with.
#[derive(Clone, Copy)]
struct Palette {
    node_fill: Hsla,
    node_stroke: Hsla,
    hot_fill: Hsla,
    hot_stroke: Hsla,
    edge: Hsla,
    message: Hsla,
    rule: Hsla,
    cluster: Hsla,
    tint: Hsla,
    note_fill: Hsla,
}

impl Palette {
    fn new(t: &Tokens) -> Self {
        Self {
            // A node is the chat card's wash (white 4%) in its 12% hairline;
            // a highlighted (`classDef`/`style`) node is blue, like a link.
            node_fill: t.veil(0x0a),
            node_stroke: t.veil(0x1f),
            hot_fill: with_alpha(t.blue, 0x1f),
            hot_stroke: with_alpha(t.blue, 0x99),
            edge: t.text_faint,
            message: t.text_muted,
            rule: t.veil(0x1f),
            cluster: t.veil(0x14),
            tint: t.veil(0x0a),
            note_fill: t.raised_bg,
        }
    }
}

fn at(origin: Point<Pixels>, p: Pt) -> Point<Pixels> {
    point(origin.x + px(p.x), origin.y + px(p.y))
}

fn bounds_of(origin: Point<Pixels>, r: Rect) -> Bounds<Pixels> {
    Bounds::new(at(origin, pt(r.x, r.y)), size(px(r.w), px(r.h)))
}

fn paint(scene: &Scene, palette: &Palette, origin: Point<Pixels>, window: &mut Window) {
    let overlay = |f: &&Frame| matches!(f.kind, FrameKind::Note | FrameKind::Activation);
    for frame in scene.frames.iter().filter(|f| !overlay(f)) {
        paint_frame(frame, palette, origin, window);
    }
    for wire in &scene.wires {
        let color = match wire.kind {
            WireKind::Edge => palette.edge,
            WireKind::Message => palette.message,
            WireKind::Lifeline | WireKind::Divider => palette.rule,
        };
        paint_wire(wire, color, origin, window);
    }
    for frame in scene.frames.iter().filter(overlay) {
        paint_frame(frame, palette, origin, window);
    }
    for node in &scene.nodes {
        paint_node(node, palette, origin, window);
    }
}

fn paint_frame(frame: &Frame, palette: &Palette, origin: Point<Pixels>, window: &mut Window) {
    let bounds = bounds_of(origin, frame.rect);
    let none = transparent_black();
    let quad = match frame.kind {
        FrameKind::Cluster => quad(bounds, px(CLUSTER_RADIUS), none, px(1.), palette.cluster, BorderStyle::Solid),
        FrameKind::Block => quad(bounds, px(BLOCK_RADIUS), none, px(1.), palette.rule, BorderStyle::Solid),
        FrameKind::Tag => quad(
            bounds,
            Corners { top_left: px(BLOCK_RADIUS), top_right: px(0.), bottom_right: px(BLOCK_RADIUS), bottom_left: px(0.) },
            palette.tint,
            px(0.),
            none,
            BorderStyle::Solid,
        ),
        FrameKind::Area => quad(bounds, px(BLOCK_RADIUS), palette.tint, px(0.), none, BorderStyle::Solid),
        FrameKind::Note => quad(bounds, px(BLOCK_RADIUS), palette.note_fill, px(1.), palette.rule, BorderStyle::Solid),
        FrameKind::Activation => {
            quad(bounds, px(ACTIVATION_RADIUS), palette.note_fill, px(1.), palette.rule, BorderStyle::Solid)
        }
    };
    window.paint_quad(quad);
}

fn paint_wire(wire: &Wire, color: Hsla, origin: Point<Pixels>, window: &mut Window) {
    let width = if wire.style == LineStyle::Thick { 2. } else { 1. };
    let mut path = PathBuilder::stroke(px(width));
    if wire.style == LineStyle::Dotted {
        path = path.dash_array(&[px(DASH), px(DASH)]);
    }
    path.move_to(at(origin, wire.start));
    for [a, b, end] in &wire.segments {
        path.cubic_bezier_to(at(origin, *end), at(origin, *a), at(origin, *b));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
    let head_width = if wire.style == LineStyle::Thick { 2. } else { CHEVRON_STROKE };
    for cap in &wire.caps {
        match *cap {
            Cap::Arrow { tip, dir } => {
                let normal = pt(-dir.y, dir.x);
                let back = tip - dir * CHEVRON;
                let mut chevron = PathBuilder::stroke(px(head_width));
                chevron.move_to(at(origin, back + normal * CHEVRON));
                chevron.line_to(at(origin, tip));
                chevron.line_to(at(origin, back - normal * CHEVRON));
                if let Ok(path) = chevron.build() {
                    window.paint_path(path, color);
                }
            }
            Cap::Circle { center } => {
                let r = 3.5;
                let bounds = bounds_of(origin, Rect { x: center.x - r, y: center.y - r, w: 2. * r, h: 2. * r });
                window.paint_quad(quad(bounds, px(r), transparent_black(), px(1.), color, BorderStyle::Solid));
            }
            Cap::Cross { center } => {
                let r = 2.5;
                let mut cross = PathBuilder::stroke(px(head_width));
                cross.move_to(at(origin, center + pt(-r, -r)));
                cross.line_to(at(origin, center + pt(r, r)));
                cross.move_to(at(origin, center + pt(r, -r)));
                cross.line_to(at(origin, center + pt(-r, r)));
                if let Ok(path) = cross.build() {
                    window.paint_path(path, color);
                }
            }
        }
    }
}

fn paint_node(node: &NodeBox, palette: &Palette, origin: Point<Pixels>, window: &mut Window) {
    let (fill, stroke) = if node.highlighted {
        (palette.hot_fill, palette.hot_stroke)
    } else {
        (palette.node_fill, palette.node_stroke)
    };
    let r = node.rect;
    let rounded = |radius: f32, window: &mut Window| {
        window.paint_quad(quad(bounds_of(origin, r), px(radius), fill, px(1.), stroke, BorderStyle::Solid));
    };
    // Polygons sit half a pixel in so their stroke stays inside the box.
    let (x, y, right, bottom) = (r.x + 0.5, r.y + 0.5, r.right() - 0.5, r.bottom() - 0.5);
    let (cx, cy) = (r.center().x, r.center().y);
    let s = slant(r.h);
    let polygon: Vec<Pt> = match node.shape {
        Shape::Rect => return rounded(NODE_RADIUS, window),
        Shape::Round => return rounded(ROUND_RADIUS.min(r.h / 2.), window),
        Shape::Stadium => return rounded(r.h / 2., window),
        Shape::Circle => return rounded(r.w / 2., window),
        Shape::DoubleCircle => {
            rounded(r.w / 2., window);
            let inset = Rect { x: r.x + 4., y: r.y + 4., w: r.w - 8., h: r.h - 8. };
            window.paint_quad(quad(
                bounds_of(origin, inset),
                px(inset.w / 2.),
                transparent_black(),
                px(1.),
                stroke,
                BorderStyle::Solid,
            ));
            return;
        }
        Shape::Subroutine => {
            rounded(SUBROUTINE_RADIUS, window);
            let mut bars = PathBuilder::stroke(px(1.));
            for bx in [r.x + SUBROUTINE_INSET, r.right() - SUBROUTINE_INSET] {
                bars.move_to(at(origin, pt(bx, r.y)));
                bars.line_to(at(origin, pt(bx, r.bottom())));
            }
            if let Ok(path) = bars.build() {
                window.paint_path(path, stroke);
            }
            return;
        }
        Shape::Cylinder => return paint_cylinder(Rect { x, y, w: right - x, h: bottom - y }, fill, stroke, origin, window),
        Shape::Diamond => vec![pt(cx, y), pt(right, cy), pt(cx, bottom), pt(x, cy)],
        Shape::Hexagon => {
            let p = r.h / 4.;
            vec![pt(x + p, y), pt(right - p, y), pt(right, cy), pt(right - p, bottom), pt(x + p, bottom), pt(x, cy)]
        }
        Shape::Asymmetric => vec![pt(x, y), pt(right, y), pt(right, bottom), pt(x, bottom), pt(x + r.h / 4., cy)],
        Shape::Parallelogram => vec![pt(x + s, y), pt(right, y), pt(right - s, bottom), pt(x, bottom)],
        Shape::ParallelogramAlt => vec![pt(x, y), pt(right - s, y), pt(right, bottom), pt(x + s, bottom)],
        Shape::Trapezoid => vec![pt(x + s, y), pt(right - s, y), pt(right, bottom), pt(x, bottom)],
        Shape::TrapezoidAlt => vec![pt(x, y), pt(right, y), pt(right - s, bottom), pt(x + s, bottom)],
    };
    let points: Vec<Point<Pixels>> = polygon.into_iter().map(|p| at(origin, p)).collect();
    let mut body = PathBuilder::fill();
    body.add_polygon(&points, true);
    if let Ok(path) = body.build() {
        window.paint_path(path, fill);
    }
    let mut outline = PathBuilder::stroke(px(1.));
    outline.add_polygon(&points, true);
    if let Ok(path) = outline.build() {
        window.paint_path(path, stroke);
    }
}

/// A database drum: an elliptical cap over a body with a rounded bottom.
fn paint_cylinder(r: Rect, fill: Hsla, stroke: Hsla, origin: Point<Pixels>, window: &mut Window) {
    let radii = at(point(px(0.), px(0.)), pt(r.w / 2., CYLINDER_RY));
    let top = r.y + CYLINDER_RY;
    let base = r.bottom() - CYLINDER_RY;
    let outline = |mut path: PathBuilder| {
        path.move_to(at(origin, pt(r.x, top)));
        path.arc_to(radii, px(0.), false, true, at(origin, pt(r.right(), top)));
        path.line_to(at(origin, pt(r.right(), base)));
        path.arc_to(radii, px(0.), false, true, at(origin, pt(r.x, base)));
        path.close();
        path
    };
    if let Ok(path) = outline(PathBuilder::fill()).build() {
        window.paint_path(path, fill);
    }
    let mut edge = outline(PathBuilder::stroke(px(1.)));
    // The cap's near rim.
    edge.move_to(at(origin, pt(r.x, top)));
    edge.arc_to(radii, px(0.), false, false, at(origin, pt(r.right(), top)));
    if let Ok(path) = edge.build() {
        window.paint_path(path, stroke);
    }
}
