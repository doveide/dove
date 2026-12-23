//! Drawing a laid-out diagram: the canvas of a ```` ```mermaid ```` block in
//! a chat reply. Nodes, frames, lines and labels are painted by one element
//! that fits the diagram to the card's width.

use std::rc::Rc;

use gpui_kit::*;

use super::{
    Diagram,
    layout::{
        self, Align, CYLINDER_RY, Cap, Frame, FrameKind, Measure, NodeBox, Pt, Rect, SUBROUTINE_INSET, Scene, Text, TextRole, Wire,
        WireKind, pt, slant,
    },
    parse::{Body, Direction, Flowchart, LineStyle, Shape},
};
use crate::theme::{Tokens, with_alpha};

/// The canvas's padding under the card's header; the card pads the sides
/// and the bottom (as the chat's code blocks do).
const PAD_TOP: f32 = 6.;
/// Node corner radii: the frame's rounded node, a `(round)` node and a
/// `[[subroutine]]`.
const NODE_RADIUS: f32 = 9.;
const ROUND_RADIUS: f32 = 16.;
const SUBROUTINE_RADIUS: f32 = 4.;
const CLUSTER_RADIUS: f32 = 10.;
const EDGE_LABEL_RADIUS: f32 = 5.;
const BLOCK_RADIUS: f32 = 6.;
const ACTIVATION_RADIUS: f32 = 2.;
/// The chevron's half-height and depth (lucide chevron at 10px: 2.5 x 5).
const CHEVRON: f32 = 2.5;
const CHEVRON_STROKE: f32 = 1.5;
const DASH: f32 = 3.;
/// A left-to-right flowchart that would draw smaller than this to fit its
/// card is laid out top down instead when that draws it larger.
const TURN_BELOW: f32 = 0.75;

/// The diagram's canvas: centred in the card when it fits, scaled down to
/// the card's width when it doesn't (a wide left-to-right flowchart laid out
/// top down first), so nothing runs off the card and there is nothing to
/// scroll sideways. The caller draws the card and its header.
pub fn render(diagram: &Diagram, t: &Tokens, _cx: &App) -> AnyElement {
    DiagramCanvas {
        diagram: diagram.clone(),
        fonts: Fonts { mono: t.mono_font.clone(), ui: t.ui_font.clone() },
        palette: Palette::new(t),
        inks: Inks::new(t),
    }
    .into_any_element()
}

#[derive(Clone)]
struct Fonts {
    mono: SharedString,
    ui: SharedString,
}

/// A diagram's scenes, laid out once per font pair: as written, and (once a
/// card too narrow for it asks) a left-to-right flowchart top down.
#[derive(Debug)]
pub(super) struct Laid {
    mono: SharedString,
    ui: SharedString,
    natural: Rc<Scene>,
    turned: Option<Option<Rc<Scene>>>,
}

struct DiagramCanvas {
    diagram: Diagram,
    fonts: Fonts,
    palette: Palette,
    inks: Inks,
}

impl IntoElement for DiagramCanvas {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for DiagramCanvas {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (diagram, fonts) = (self.diagram.clone(), self.fonts.clone());
        let layout = window.request_measured_layout(style, move |known, available, _, cx| {
            let width = known.width.map(f32::from).unwrap_or(match available.width {
                AvailableSpace::Definite(width) => f32::from(width),
                AvailableSpace::MinContent => 0.,
                AvailableSpace::MaxContent => f32::INFINITY,
            });
            let (scene, scale) = scene_for(&diagram, &fonts, width, cx);
            let width = if width.is_finite() { width } else { scene.width * scale };
            size(px(width), px(PAD_TOP + scene.height * scale))
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (scene, scale) = scene_for(&self.diagram, &self.fonts, f32::from(bounds.size.width), cx);
        let left = ((bounds.size.width - px(scene.width * scale)) / 2.).max(px(0.));
        let place = Place { origin: point(bounds.origin.x + left, bounds.origin.y + px(PAD_TOP)), scale };
        paint(&scene, &self.palette, place, window);
        for text in &scene.texts {
            paint_text(text, &self.inks, &self.fonts, place, window, cx);
        }
    }
}

/// The scene to draw `width` wide, and the scale that fits it.
fn scene_for(diagram: &Diagram, fonts: &Fonts, width: f32, cx: &App) -> (Rc<Scene>, f32) {
    let inner = &diagram.0;
    let mut cache = inner.laid.borrow_mut();
    if cache.as_ref().is_some_and(|laid| laid.mono != fonts.mono || laid.ui != fonts.ui) {
        *cache = None;
    }
    let laid = cache.get_or_insert_with(|| Laid {
        mono: fonts.mono.clone(),
        ui: fonts.ui.clone(),
        natural: Rc::new(lay_out(&inner.body, &TextMeasure::new(fonts, cx))),
        turned: None,
    });
    fit(laid, width, || turned(&inner.body).map(|chart| layout::flowchart(&chart, &TextMeasure::new(fonts, cx))))
}

fn lay_out(body: &Body, measure: &dyn Measure) -> Scene {
    match body {
        Body::Flowchart(chart) => layout::flowchart(chart, measure),
        Body::Sequence(seq) => layout::sequence(seq, measure),
    }
}

/// A left-to-right (or right-to-left) flowchart laid top down (bottom up);
/// `None` for any other diagram.
fn turned(body: &Body) -> Option<Flowchart> {
    let Body::Flowchart(chart) = body else { return None };
    let direction = match chart.direction {
        Direction::LeftRight => Direction::TopDown,
        Direction::RightLeft => Direction::BottomUp,
        Direction::TopDown | Direction::BottomUp => return None,
    };
    Some(Flowchart { direction, ..chart.clone() })
}

/// The scene that draws largest `width` wide and its scale (at most 1): the
/// diagram as written, or `turn`'s layout when the one as written would
/// shrink below [`TURN_BELOW`] and the turned one shrinks less.
fn fit(laid: &mut Laid, width: f32, turn: impl FnOnce() -> Option<Scene>) -> (Rc<Scene>, f32) {
    let scale = |scene: &Scene| if width > 0. { (width / scene.width).min(1.) } else { 1. };
    let natural = scale(&laid.natural);
    if natural >= TURN_BELOW {
        return (laid.natural.clone(), natural);
    }
    match laid.turned.get_or_insert_with(|| turn().map(Rc::new)) {
        Some(turned) if scale(turned) > natural => (turned.clone(), scale(turned)),
        _ => (laid.natural.clone(), natural),
    }
}

/// Text widths from the font's advances.
struct TextMeasure<'a> {
    system: &'a TextSystem,
    mono: FontId,
    ui: FontId,
    ui_medium: FontId,
}

impl<'a> TextMeasure<'a> {
    fn new(fonts: &Fonts, cx: &'a App) -> Self {
        let system = cx.text_system();
        Self {
            system,
            mono: system.resolve_font(&font(fonts.mono.clone())),
            ui: system.resolve_font(&font(fonts.ui.clone())),
            ui_medium: system.resolve_font(&Font { weight: FontWeight::MEDIUM, ..font(fonts.ui.clone()) }),
        }
    }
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
        text.chars().map(|ch| self.system.advance(font, px(size), ch).map_or(size * 0.6, |advance| f32::from(advance.width))).sum()
    }
}

/// The token colours the labels are drawn in.
#[derive(Clone, Copy)]
struct Inks {
    title: Hsla,
    accent: Hsla,
    muted: Hsla,
    secondary: Hsla,
}

impl Inks {
    fn new(t: &Tokens) -> Self {
        Self { title: t.code_text, accent: t.blue, muted: t.text_muted, secondary: t.text_secondary }
    }
}

fn paint_text(text: &Text, inks: &Inks, fonts: &Fonts, place: Place, window: &mut Window, cx: &mut App) {
    let role = text.role;
    let color = match role {
        TextRole::NodeTitle => inks.title,
        TextRole::NodeCaption if text.accent => inks.accent,
        TextRole::NodeCaption | TextRole::ClusterTitle | TextRole::BlockLabel => inks.muted,
        TextRole::EdgeLabel | TextRole::Message | TextRole::Note | TextRole::BlockTag => inks.secondary,
    };
    let mut face = font(if role.mono() { fonts.mono.clone() } else { fonts.ui.clone() });
    if role.medium() {
        face.weight = FontWeight::MEDIUM;
    }
    let run = TextRun { len: text.text.len(), font: face, color, background_color: None, underline: None, strikethrough: None };
    // One line each (a shaped line can't break); a stray break reads as a space.
    let label = if text.text.contains('\n') { SharedString::from(text.text.replace('\n', " ")) } else { text.text.clone() };
    let line = window.text_system().shape_line(label, place.len(role.size()), &[run], None);
    let line_height = place.len(role.line_height());
    let r = place.rect(text.rect);
    let x = match text.align {
        Align::Center => r.origin.x + (r.size.width - line.width) / 2.,
        Align::Start => r.origin.x,
    };
    let y = r.origin.y + (r.size.height - line_height) / 2.;
    line.paint(point(x, y), line_height, TextAlign::Left, None, window, cx).ok();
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
            node_fill: t.surface_subtle,
            node_stroke: t.border_default,
            hot_fill: with_alpha(t.blue, 0x1f),
            hot_stroke: with_alpha(t.blue, 0x99),
            edge: t.text_muted,
            message: t.text_muted,
            rule: t.border_default,
            cluster: t.border_subtle,
            tint: t.surface_subtle,
            note_fill: t.raised_bg,
        }
    }
}

/// Where a scene is drawn and at what scale. Strokes keep their width: a
/// hairline stays a hairline in a diagram drawn smaller.
#[derive(Clone, Copy)]
struct Place {
    origin: Point<Pixels>,
    scale: f32,
}

impl Place {
    fn at(self, p: Pt) -> Point<Pixels> {
        point(self.origin.x + self.len(p.x), self.origin.y + self.len(p.y))
    }

    fn rect(self, r: Rect) -> Bounds<Pixels> {
        Bounds::new(self.at(pt(r.x, r.y)), size(self.len(r.w), self.len(r.h)))
    }

    fn len(self, length: f32) -> Pixels {
        px(length * self.scale)
    }
}

fn paint(scene: &Scene, palette: &Palette, place: Place, window: &mut Window) {
    let overlay = |f: &&Frame| matches!(f.kind, FrameKind::EdgeLabel | FrameKind::Note | FrameKind::Activation);
    for frame in scene.frames.iter().filter(|f| !overlay(f)) {
        paint_frame(frame, palette, place, window);
    }
    for wire in &scene.wires {
        let color = match wire.kind {
            WireKind::Edge => palette.edge,
            WireKind::Message => palette.message,
            WireKind::Lifeline | WireKind::Divider => palette.rule,
        };
        paint_wire(wire, color, place, window);
    }
    for frame in scene.frames.iter().filter(overlay) {
        paint_frame(frame, palette, place, window);
    }
    for node in &scene.nodes {
        paint_node(node, palette, place, window);
    }
}

fn paint_frame(frame: &Frame, palette: &Palette, place: Place, window: &mut Window) {
    let bounds = place.rect(frame.rect);
    let none = transparent_black();
    let quad = match frame.kind {
        FrameKind::Cluster => quad(bounds, place.len(CLUSTER_RADIUS), none, px(1.), palette.cluster, BorderStyle::Solid),
        FrameKind::EdgeLabel => quad(bounds, place.len(EDGE_LABEL_RADIUS), palette.note_fill, px(1.), palette.rule, BorderStyle::Solid),
        FrameKind::Block => quad(bounds, place.len(BLOCK_RADIUS), none, px(1.), palette.rule, BorderStyle::Solid),
        FrameKind::Tag => quad(
            bounds,
            Corners { top_left: place.len(BLOCK_RADIUS), top_right: px(0.), bottom_right: place.len(BLOCK_RADIUS), bottom_left: px(0.) },
            palette.tint,
            px(0.),
            none,
            BorderStyle::Solid,
        ),
        FrameKind::Area => quad(bounds, place.len(BLOCK_RADIUS), palette.tint, px(0.), none, BorderStyle::Solid),
        FrameKind::Note => quad(bounds, place.len(BLOCK_RADIUS), palette.note_fill, px(1.), palette.rule, BorderStyle::Solid),
        FrameKind::Activation => quad(bounds, place.len(ACTIVATION_RADIUS), palette.note_fill, px(1.), palette.rule, BorderStyle::Solid),
    };
    window.paint_quad(quad);
}

fn paint_wire(wire: &Wire, color: Hsla, place: Place, window: &mut Window) {
    let width = if wire.style == LineStyle::Thick { 2. } else { 1. };
    let mut path = PathBuilder::stroke(px(width));
    if wire.style == LineStyle::Dotted {
        path = path.dash_array(&[px(DASH), px(DASH)]);
    }
    path.move_to(place.at(wire.start));
    for [a, b, end] in &wire.segments {
        path.cubic_bezier_to(place.at(*end), place.at(*a), place.at(*b));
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
                chevron.move_to(place.at(back + normal * CHEVRON));
                chevron.line_to(place.at(tip));
                chevron.line_to(place.at(back - normal * CHEVRON));
                if let Ok(path) = chevron.build() {
                    window.paint_path(path, color);
                }
            }
            Cap::Circle { center } => {
                let r = 3.5;
                let bounds = place.rect(Rect { x: center.x - r, y: center.y - r, w: 2. * r, h: 2. * r });
                window.paint_quad(quad(bounds, place.len(r), transparent_black(), px(1.), color, BorderStyle::Solid));
            }
            Cap::Cross { center } => {
                let r = 2.5;
                let mut cross = PathBuilder::stroke(px(head_width));
                cross.move_to(place.at(center + pt(-r, -r)));
                cross.line_to(place.at(center + pt(r, r)));
                cross.move_to(place.at(center + pt(r, -r)));
                cross.line_to(place.at(center + pt(-r, r)));
                if let Ok(path) = cross.build() {
                    window.paint_path(path, color);
                }
            }
        }
    }
}

fn paint_node(node: &NodeBox, palette: &Palette, place: Place, window: &mut Window) {
    let (fill, stroke) = if node.highlighted { (palette.hot_fill, palette.hot_stroke) } else { (palette.node_fill, palette.node_stroke) };
    let r = node.rect;
    let rounded = |radius: f32, window: &mut Window| {
        window.paint_quad(quad(place.rect(r), place.len(radius), fill, px(1.), stroke, BorderStyle::Solid));
    };
    // Polygons sit half a pixel in so their stroke stays inside the box.
    let half = 0.5 / place.scale;
    let (x, y, right, bottom) = (r.x + half, r.y + half, r.right() - half, r.bottom() - half);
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
            window.paint_quad(quad(place.rect(inset), place.len(inset.w / 2.), transparent_black(), px(1.), stroke, BorderStyle::Solid));
            return;
        }
        Shape::Subroutine => {
            rounded(SUBROUTINE_RADIUS, window);
            let mut bars = PathBuilder::stroke(px(1.));
            for bx in [r.x + SUBROUTINE_INSET, r.right() - SUBROUTINE_INSET] {
                bars.move_to(place.at(pt(bx, r.y)));
                bars.line_to(place.at(pt(bx, r.bottom())));
            }
            if let Ok(path) = bars.build() {
                window.paint_path(path, stroke);
            }
            return;
        }
        Shape::Cylinder => return paint_cylinder(Rect { x, y, w: right - x, h: bottom - y }, fill, stroke, place, window),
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
    let points: Vec<Point<Pixels>> = polygon.into_iter().map(|p| place.at(p)).collect();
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
fn paint_cylinder(r: Rect, fill: Hsla, stroke: Hsla, place: Place, window: &mut Window) {
    let radii = point(place.len(r.w / 2.), place.len(CYLINDER_RY));
    let top = r.y + CYLINDER_RY;
    let base = r.bottom() - CYLINDER_RY;
    let outline = |mut path: PathBuilder| {
        path.move_to(place.at(pt(r.x, top)));
        path.arc_to(radii, px(0.), false, true, place.at(pt(r.right(), top)));
        path.line_to(place.at(pt(r.right(), base)));
        path.arc_to(radii, px(0.), false, true, place.at(pt(r.x, base)));
        path.close();
        path
    };
    if let Ok(path) = outline(PathBuilder::fill()).build() {
        window.paint_path(path, fill);
    }
    let mut edge = outline(PathBuilder::stroke(px(1.)));
    // The cap's near rim.
    edge.move_to(place.at(pt(r.x, top)));
    edge.arc_to(radii, px(0.), false, false, place.at(pt(r.right(), top)));
    if let Ok(path) = edge.build() {
        window.paint_path(path, stroke);
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse;
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    /// Every character 7px wide in mono, 5px otherwise.
    struct Fixed;

    impl Measure for Fixed {
        fn width(&self, text: &str, role: TextRole) -> f32 {
            text.chars().count() as f32 * if role.mono() { 7. } else { 5. }
        }
    }

    fn laid(src: &str) -> (Body, Laid) {
        let body = parse(src).expect("parses").body;
        let natural = Rc::new(lay_out(&body, &Fixed));
        (body, Laid { mono: "mono".into(), ui: "ui".into(), natural, turned: None })
    }

    const WIDE: &str = "flowchart LR\nsheet[settings/sheet.rs] --> store[SettingsStore]\ntabs[panes/panel_tabs.rs] --> sheet\nstore --> theme[theme/mod.rs]\ntheme --> render[window render]";

    #[test]
    fn a_diagram_never_draws_wider_than_its_card() {
        let (body, mut laid) = laid(WIDE);
        let natural = laid.natural.width;
        for width in [120., 300., natural - 1., natural, natural + 200.] {
            let (scene, scale) = fit(&mut laid, width, || turned(&body).map(|chart| layout::flowchart(&chart, &Fixed)));
            assert!(scene.width * scale <= width + 0.01, "{} at {scale} in {width}", scene.width);
            assert!(scale <= 1.);
        }
    }

    #[test]
    fn a_wide_left_to_right_chart_in_a_narrow_card_turns_top_down() {
        let (body, mut laid) = laid(WIDE);
        let natural = laid.natural.width;
        // Fits, or nearly: drawn as written.
        let (scene, scale) = fit(&mut laid, natural, || panic!("no need to turn"));
        assert!(Rc::ptr_eq(&scene, &laid.natural) && (scale - 1.).abs() < f32::EPSILON);
        // Far too narrow: top down, drawn larger than the chart as written.
        let width = natural / 3.;
        let (scene, scale) = fit(&mut laid, width, || turned(&body).map(|chart| layout::flowchart(&chart, &Fixed)));
        assert!(!Rc::ptr_eq(&scene, &laid.natural));
        assert!(scene.width < natural && scale > width / natural);
    }
}
