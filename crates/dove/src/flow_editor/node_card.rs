//! A node on the canvas at a zoom (135464): the head tinted with the node's
//! colour (its icon, title and muted tag, a run's state at the right), the
//! pin rows' labels, the body (the model select, tool chips, a command, a
//! quoted question, a problem in red with its Fix), and the "can ask"
//! footer. The pins themselves are painted over the card by the canvas
//! (`paint::paint_port`) at the anchors `geometry::card` computed, so labels
//! and pins line up.
//!
//! A card listens to the mouse only on its model select and its Fix button;
//! the canvas hit-tests everything else itself.

use std::{rc::Rc, time::Duration};

use dove_agents::NodeState;
use dove_flow::model::{Node, NodeColor, NodeKind, PinType};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::geometry::{self, Card, Line, LiveTone, Lod, Pin, Pos, Side, ToolChip};
use crate::theme::{FlowTokens, Tokens, with_alpha};

/// What a run adds to a card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardRun {
    pub state: Option<NodeState>,
    /// Not reached yet at the moment a replay shows.
    pub dim: bool,
    /// Paused here: why, with a Fix.
    pub fix: Option<String>,
}

type Click = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>;

pub struct CardView<'a> {
    pub node: &'a Node,
    pub card: &'a Card,
    /// Top left, canvas-local screen px.
    pub screen: Pos,
    pub zoom: f32,
    pub selected: bool,
    /// Something is wrong with it: a red border.
    pub problem: bool,
    /// Added by Build with AI and not kept yet: "added by AI".
    pub ai: bool,
    pub run: Option<&'a CardRun>,
    /// Added since the editor opened: fades in once (its generation, the fade).
    pub fresh: Option<(u64, Duration)>,
    /// The model select was clicked (the picker opens at the select's anchor).
    pub on_model: Option<Click>,
    /// The problem's (or a paused run's) Fix was clicked.
    pub on_fix: Option<Click>,
    /// A turned-off node's Install or "Use X instead" was clicked.
    pub on_off: Option<Rc<dyn Fn(OffAction, &mut Window, &mut App)>>,
}

/// What a node turned off for a missing MCP server was asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OffAction {
    /// Set the server up (Settings › Tools and MCP servers).
    Install,
    /// Use the installed server the card names.
    Instead,
}

/// A colour's hue on this theme.
pub fn hue(color: NodeColor, t: &Tokens) -> Hsla {
    match color {
        NodeColor::Teal => t.teal,
        NodeColor::Indigo => t.indigo,
        NodeColor::Pink => t.pink,
        NodeColor::Orange => t.orange,
        NodeColor::Blue => t.blue,
        NodeColor::Grey => t.flow.grey,
        NodeColor::Green => t.green,
        NodeColor::Yellow => t.yellow,
    }
}

/// A head's tint: the hue at 0x38.
pub fn head_tint(color: NodeColor, t: &Tokens) -> Hsla {
    with_alpha(hue(color, t), 0x38)
}

/// A pin type's colour.
pub fn pin_color(ty: PinType, f: &FlowTokens) -> Hsla {
    match ty {
        PinType::Text => f.pin_text,
        PinType::Files => f.pin_files,
        PinType::YesNo => f.pin_yesno,
        PinType::List => f.pin_list,
    }
}

/// A node's icon: its kind's, and for agents the one its colour stands for
/// (Analyst's braces, Reverser's lightbulb, Coder's pencil).
pub fn node_icon(node: &Node) -> IconName {
    match &node.kind {
        NodeKind::Agent(_) => match geometry::node_color(node) {
            NodeColor::Teal => IconName::Braces,
            NodeColor::Indigo => IconName::Lightbulb,
            NodeColor::Pink => IconName::Pencil,
            NodeColor::Orange => IconName::FlaskConical,
            NodeColor::Blue => IconName::Eye,
            _ => IconName::Sparkle,
        },
        kind => kind_icon(kind),
    }
}

/// A kind's icon, as "Add a node" shows it.
pub fn kind_icon(kind: &NodeKind) -> IconName {
    match kind {
        NodeKind::Agent(_) => IconName::Sparkles,
        NodeKind::TeamLead(_) | NodeKind::Swarm { .. } => IconName::Bot,
        NodeKind::SwarmInput | NodeKind::SwarmOutput { .. } => IconName::ArrowRight,
        NodeKind::Branch { .. } => IconName::GitFork,
        NodeKind::Parallel { .. } => IconName::Columns2,
        NodeKind::WaitForAll { .. } => IconName::GitMerge,
        NodeKind::LoopUntil { .. } => IconName::Repeat,
        NodeKind::AskMeFirst { .. } => IconName::Eye,
        NodeKind::RunCommand { .. } => IconName::SquareTerminal,
        NodeKind::RunTests { .. } => IconName::FlaskConical,
        NodeKind::Build { .. } => IconName::Package,
        NodeKind::Commit { .. } => IconName::GitCommitHorizontal,
        NodeKind::OpenPullRequest { .. } => IconName::GitPullRequest,
        NodeKind::McpTool { .. } => IconName::LayoutGrid,
        NodeKind::OnPrompt => IconName::Play,
        NodeKind::OnPrComment { .. } | NodeKind::OnPullRequest { .. } => IconName::GitPullRequest,
        NodeKind::OnFileSave { .. } => IconName::FileText,
        NodeKind::OnSchedule { .. } => IconName::Clock,
        NodeKind::OnMerge { .. } => IconName::GitMerge,
        NodeKind::OnIssue { .. } => IconName::CircleDot,
        NodeKind::ReportToYou(_) => IconName::Send,
    }
}

/// A model select's logo: the provider's, else the globe.
pub fn model_glyph(logo: Option<&'static str>, size: f32, color: Hsla) -> AnyElement {
    match logo {
        Some(logo) => svg().path(logo).flex_none().size(px(size)).text_color(color).into_any_element(),
        None => Icon::new(IconName::Globe).size(px(size + 3.)).text_color(color).into_any_element(),
    }
}

/// The node's model select as cards draw it (also the inspector's look).
fn model_chip(node: &str, selector: &str, z: f32, t: &Tokens, on_model: Option<&Click>) -> Stateful<Div> {
    let (name, logo) = super::models::label(selector);
    let mut chip = h_flex()
        .id("model")
        .flex_1()
        .min_w_0()
        .h(px(21. * z))
        .px(px(7. * z))
        .gap(px(6. * z))
        .rounded(px(6. * z))
        .bg(t.flow.chip_bg)
        .child(model_glyph(logo, 12. * z, t.text))
        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5 * z)).text_color(t.text).child(name))
        .child(Icon::new(IconName::ChevronDown).size(px(14. * z)).text_color(t.text_secondary));
    if let Some(on_model) = on_model.cloned() {
        chip = chip.relative().child(crate::ai::picker::anchor(super::card_model_key(node))).cursor_pointer().on_mouse_down(
            MouseButton::Left,
            move |event, window, cx| {
                cx.stop_propagation();
                on_model(event.position, window, cx);
            },
        );
    }
    chip
}

fn tool_chip(chip: &ToolChip, z: f32, t: &Tokens) -> Div {
    let icon = match chip {
        ToolChip::Server(..) => IconName::LayoutGrid,
        ToolChip::Builtin(dove_flow::model::Builtin::EditFiles) => IconName::Pencil,
        ToolChip::Builtin(dove_flow::model::Builtin::Terminal) => IconName::SquareTerminal,
        ToolChip::Builtin(dove_flow::model::Builtin::Web | dove_flow::model::Builtin::Browser) => IconName::Globe,
        ToolChip::Builtin(_) => IconName::Wrench,
        ToolChip::Asks(_) => IconName::Reply,
    };
    h_flex()
        .flex_none()
        .h(px(21. * z))
        .pl(px(5. * z))
        .pr(px(6. * z))
        .gap(px(4. * z))
        .rounded(px(4. * z))
        .bg(t.flow.tool_chip_bg)
        .child(Icon::new(icon).size(px(13. * z)).text_color(t.text_secondary))
        .child(div().text_size(px(10.5 * z)).text_color(t.text_secondary).child(chip.label()))
}

fn line_element(line: &Line, inner: f32, z: f32, t: &Tokens, view: &CardView) -> AnyElement {
    let height = px(line.height(inner) * z);
    match line {
        Line::Model(selector) => {
            let fix = view.problem.then_some(()).and(view.on_fix.as_ref()).cloned();
            h_flex()
                .w_full()
                .h(height)
                .gap(px(6. * z))
                .child(model_chip(view.node.id.as_str(), selector, z, t, view.on_model.as_ref()))
                .children(fix.map(|fix| {
                    div()
                        .id("fix")
                        .flex_none()
                        .h(px(21. * z))
                        .px(px(10. * z))
                        .flex()
                        .items_center()
                        .rounded(px(6. * z))
                        .border_1()
                        .border_color(t.border_strong)
                        .text_size(px(12. * z))
                        .text_color(t.text)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                            cx.stop_propagation();
                            fix(event.position, window, cx);
                        })
                        .child("Fix")
                }))
                .into_any_element()
        }
        Line::Lead(selector) => h_flex()
            .w_full()
            .h(height)
            .gap(px(8. * z))
            .child(div().flex_none().text_size(px(11. * z)).text_color(t.text_muted).child("Lead"))
            .child(model_chip(view.node.id.as_str(), selector, z, t, view.on_model.as_ref()))
            .into_any_element(),
        Line::Tools(chips) => h_flex()
            .w_full()
            .h(height)
            .gap(px(4. * z))
            .overflow_hidden()
            .children(chips.iter().map(|chip| tool_chip(chip, z, t)))
            .into_any_element(),
        Line::Members(members) => h_flex()
            .w_full()
            .h(height)
            .gap(px(4. * z))
            .overflow_hidden()
            .children(members.iter().map(|(name, color)| {
                h_flex()
                    .flex_none()
                    .h(px(17. * z))
                    .px(px(5. * z))
                    .gap(px(4. * z))
                    .rounded(px(4. * z))
                    .bg(with_alpha(hue(*color, t), 0x2e))
                    .child(div().size(px(5. * z)).rounded_full().bg(hue(*color, t)))
                    .child(div().text_size(px(10.5 * z)).text_color(t.text).child(name.clone()))
            }))
            .into_any_element(),
        Line::Muted(text) => {
            div().w_full().h(height).truncate().text_size(px(11. * z)).text_color(t.text_muted).child(text.clone()).into_any_element()
        }
        Line::Hint(text) => {
            div().w_full().h(height).truncate().text_size(px(10.5 * z)).text_color(t.text_faint).child(text.clone()).into_any_element()
        }
        Line::Text(text) => div()
            .w_full()
            .h(height)
            .overflow_hidden()
            .text_size(px(11. * z))
            .line_height(px(15. * z))
            .text_color(t.text_muted)
            .child(text.clone())
            .into_any_element(),
        Line::Quote(text) => div()
            .w_full()
            .h(height)
            .overflow_hidden()
            .text_size(px(10.5 * z))
            .line_height(px(14. * z))
            .text_color(t.text_muted)
            .child(text.clone())
            .into_any_element(),
        Line::Mono(text) => h_flex()
            .w_full()
            .h(height)
            .px(px(6. * z))
            .rounded(px(5. * z))
            .bg(t.flow.chip_bg)
            .child(div().truncate().font_family(t.mono_font.clone()).text_size(px(10.5 * z)).text_color(t.text).child(text.clone()))
            .into_any_element(),
        Line::Problem(text) => h_flex()
            .w_full()
            .h(height)
            .px(px(8. * z))
            .gap(px(6. * z))
            .items_start()
            .pt(px(6. * z))
            .rounded(px(6. * z))
            .bg(with_alpha(t.red, 0x1f))
            .child(Icon::new(IconName::TriangleAlert).flex_none().size(px(13. * z)).text_color(t.red))
            .child(div().flex_1().min_w_0().text_size(px(11. * z)).line_height(px(15. * z)).text_color(t.text).child(text.clone()))
            .into_any_element(),
        Line::TurnedOff { text, instead } => {
            let click = |id: &'static str, action: OffAction| {
                let on_off = view.on_off.clone();
                div().id(id).flex_none().flex().items_center().rounded(px(6. * z)).cursor_pointer().when_some(on_off, |button, on_off| {
                    button.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        on_off(action, window, cx);
                    })
                })
            };
            v_flex()
                .w_full()
                .h(height)
                .gap(px(geometry::BODY_GAP * z))
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(6. * z))
                        .px(px(7. * z))
                        .py(px(6. * z))
                        .rounded(px(6. * z))
                        .bg(with_alpha(t.yellow, 0x1f))
                        .child(Icon::new(IconName::TriangleAlert).flex_none().size(px(12. * z)).text_color(t.yellow))
                        .child(
                            div().flex_1().min_w_0().text_size(px(11. * z)).line_height(px(15. * z)).text_color(t.text).child(text.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .h(px(23. * z))
                        .gap(px(6. * z))
                        .child(
                            click("install", OffAction::Install)
                                .h(px(21. * z))
                                .px(px(9. * z))
                                .bg(t.primary)
                                .text_size(px(12. * z))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.on_primary)
                                .child("Install"),
                        )
                        .children(instead.clone().map(|server| {
                            click("instead", OffAction::Instead)
                                .h(px(23. * z))
                                .px(px(10. * z))
                                .border_1()
                                .border_color(t.border_strong)
                                .text_size(px(12. * z))
                                .text_color(t.text)
                                .child(format!("Use {server} instead"))
                        })),
                )
                .into_any_element()
        }
        Line::LiveStatus { text, right, tone } => {
            let (bg, ink, dot_color) = match tone {
                LiveTone::Running => (with_alpha(t.blue, 0x1a), t.text, Some(t.blue)),
                LiveTone::Done => (with_alpha(t.green, 0x14), t.text_secondary, Some(t.green)),
                LiveTone::NeedsYou => (with_alpha(t.yellow, 0x24), t.text, Some(t.yellow)),
                LiveTone::Failed => (with_alpha(t.red, 0x20), t.red, Some(t.red)),
                LiveTone::Muted => (t.surface_subtle, t.text_muted, None),
            };
            h_flex()
                .w_full()
                .h(height)
                .px(px(6. * z))
                .gap(px(5. * z))
                .rounded(px(5. * z))
                .bg(bg)
                .children(dot_color.map(|color| div().flex_none().size(px(5. * z)).rounded_full().bg(color)))
                .child(div().flex_1().min_w_0().truncate().text_size(px(10.5 * z)).text_color(ink).child(text.clone()))
                .children(right.clone().map(|right| {
                    div().flex_none().font_family(t.mono_font.clone()).text_size(px(10. * z)).text_color(t.text_muted).child(right)
                }))
                .into_any_element()
        }
    }
}

fn helper_row(label: &str, top: bool, z: f32, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .w_full()
        .h(px(geometry::HELPER_H * z))
        .justify_center()
        .gap(px(5. * z))
        .map(|row| if top { row.border_b_1() } else { row.border_t_1() })
        .border_color(t.border_subtle)
        .child(Icon::new(IconName::Reply).size(px(12. * z)).text_color(t.text_muted))
        .child(div().text_size(px(10.5 * z)).text_color(t.text_muted).child(label.to_owned()))
}

/// A head tag: a pill for "waits for both" and "up to 3 at once", muted
/// words otherwise ("added by AI", "yes / no"). It is what gives way (cut
/// short) when a run's state icon needs the room.
fn tag_element(tag: &str, color: NodeColor, z: f32, t: &Tokens) -> Div {
    if !(tag.starts_with("waits") || tag.starts_with("up to")) {
        return div().min_w_0().truncate().text_size(px(10.5 * z)).text_color(t.text_muted).child(tag.to_owned());
    }
    div()
        .min_w_0()
        .truncate()
        .px(px(6. * z))
        .rounded(px(4. * z))
        .bg(with_alpha(hue(color, t), 0x33))
        .text_size(px(10. * z))
        .text_color(t.text_secondary)
        .child(tag.to_owned())
}

pub fn render(view: CardView, t: &Tokens) -> AnyElement {
    let f = &t.flow;
    let z = view.zoom;
    let card = view.card;
    let lod = geometry::lod(z);
    let [w, h] = card.size;
    let color = card.color;

    let state = view.run.and_then(|run| run.state.as_ref());
    let paused = view.run.and_then(|run| run.fix.clone());
    let (border, border_w) = if paused.is_some() || view.problem || matches!(state, Some(NodeState::Failed(_))) {
        (t.red, 1.5)
    } else if matches!(state, Some(NodeState::NeedsYou)) {
        (t.yellow, 1.5)
    } else if view.ai {
        (f.ai, 1.5)
    } else if view.selected || matches!(state, Some(NodeState::Running)) {
        (f.selection, 1.5)
    } else if matches!(state, Some(NodeState::Done)) && !view.node.kind.is_trigger() {
        (with_alpha(f.done, 0x70), 1.)
    } else {
        (f.node_border, 1.)
    };
    // Turned off for a missing server: yellow and dashed, at full strength
    // so its note and buttons read.
    let turned_off = card.lines.iter().any(|line| matches!(line, Line::TurnedOff { .. }));
    let dim = view.run.is_some_and(|run| run.dim)
        || (view.node.off && !turned_off)
        || matches!(state, Some(NodeState::Queued | NodeState::Skipped));
    let bg = if view.selected || matches!(state, Some(NodeState::Running)) { f.node_bg_selected } else { f.node_bg };
    let (border, border_w) = if turned_off && paused.is_none() && !view.problem { (t.yellow, 1.5) } else { (border, border_w) };
    // AI's change not kept yet: its border dashed purple, as is a node turned off for a missing server.
    let dashed = (turned_off || view.ai) && paused.is_none() && !view.problem;

    let mut el = v_flex()
        .absolute()
        .left(px(view.screen[0]))
        .top(px(view.screen[1]))
        .w(px(w * z))
        .h(px(h * z))
        .rounded(px(geometry::RADIUS * z))
        .bg(bg)
        .border(px(border_w))
        .border_color(border)
        .when(dashed, |el| el.border_dashed())
        .shadow(vec![f.node_shadow.clone()])
        .overflow_hidden()
        .when(dim, |el| el.opacity(0.45));

    if lod == Lod::Header {
        return el.bg(head_tint(color, t)).into_any_element();
    }

    if let Some(helper) = card.helper.as_ref().filter(|helper| helper.top) {
        el = el.child(helper_row(&helper.label, true, z, t));
    }

    // Head: icon, title, tag, a run's state (a trigger just starts it: none).
    let state_icon = match state.filter(|_| !view.node.kind.is_trigger()) {
        Some(NodeState::Done) => Some(Icon::new(IconName::CircleCheck).flex_none().size(px(14. * z)).text_color(f.done).into_any_element()),
        Some(NodeState::Running) => Some(crate::kit::spinner(14. * z, f.running).into_any_element()),
        Some(NodeState::Failed(_)) => {
            Some(Icon::new(IconName::TriangleAlert).flex_none().size(px(14. * z)).text_color(f.failed).into_any_element())
        }
        Some(NodeState::NeedsYou | NodeState::Waiting) => {
            Some(Icon::new(IconName::Clock).flex_none().size(px(14. * z)).text_color(t.yellow).into_any_element())
        }
        _ => None,
    };
    let tag = if view.ai { Some("added by AI".to_owned()) } else { card.tag.clone() };
    let head = h_flex()
        .flex_none()
        .w_full()
        .h(px(geometry::HEAD_H * z))
        .px(px(8. * z))
        .gap(px(7. * z))
        .bg(head_tint(color, t))
        .child(Icon::new(node_icon(view.node)).flex_none().size(px(13. * z)).text_color(hue(color, t)))
        .child(
            div()
                .flex_none()
                .max_w(px((w - 50.) * z))
                .truncate()
                .text_size(px(12.5 * z))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(card.title.clone()),
        )
        .children(tag.map(|tag| tag_element(&tag, color, z, t)))
        .child(div().flex_1())
        .children((view.node.off && !turned_off).then(|| div().text_size(px(10.5 * z)).text_color(t.text_muted).child("off")))
        .children(state_icon);
    el = el.child(head);

    // Pin rows: the labels (pins are painted by the canvas). A thicker
    // border takes its extra from the inset, twice over (a border snaps to
    // whole device pixels), so labels stay put and long ones still fit.
    if !card.rows.is_empty() {
        let inset = geometry::LABEL_INSET * z - 2. * (border_w - 1.);
        let mut pins = v_flex().flex_none().w_full().pt(px(geometry::PINS_TOP * z)).pb(px(geometry::PINS_BOTTOM * z));
        for cells in &card.rows {
            let label = |index: Option<usize>, right: bool| -> AnyElement {
                match index.and_then(|ix| card.ports.get(ix)) {
                    Some(slot) if lod == Lod::Full => {
                        let ink = match slot.pin {
                            Pin::Exec => t.text_muted,
                            _ => t.text_secondary,
                        };
                        div()
                            .min_w_0()
                            .truncate()
                            .when(right, |label| label.text_right())
                            .text_color(ink)
                            .child(slot.label.clone())
                            .into_any_element()
                    }
                    _ => div().into_any_element(),
                }
            };
            pins = pins.child(
                h_flex()
                    .w_full()
                    .h(px(geometry::ROW_H * z))
                    .pl(px(inset))
                    .pr(px(inset))
                    .gap(px(5. * z))
                    .text_size(px(11.5 * z))
                    .child(label(cells[0], false))
                    .child(div().flex_1())
                    .child(label(cells[1], true)),
            );
        }
        el = el.child(pins);
    }

    // Body.
    let inner = w - 2. * geometry::BODY_X;
    if !card.lines.is_empty() {
        let mut body = v_flex()
            .flex_none()
            .w_full()
            .pt(px(geometry::BODY_TOP * z))
            .pb(px(geometry::BODY_BOTTOM * z))
            .px(px(geometry::BODY_X * z))
            .gap(px(geometry::BODY_GAP * z));
        for line in &card.lines {
            body = if lod == Lod::Full {
                body.child(line_element(line, inner, z, t, &view))
            } else {
                body.child(div().h(px(line.height(inner) * z)))
            };
        }
        el = el.child(body);
    }
    if let Some(reason) = paused {
        let fix = view.on_fix.clone();
        el = el.child(
            h_flex()
                .flex_none()
                .mx(px(8. * z))
                .mb(px(8. * z))
                .gap(px(6. * z))
                .child(Icon::new(IconName::TriangleAlert).size(px(12. * z)).text_color(t.red))
                .child(div().flex_1().min_w_0().truncate().text_size(px(11. * z)).text_color(t.red).child(reason))
                .children(fix.map(|fix| {
                    div()
                        .id("paused-fix")
                        .px(px(8. * z))
                        .rounded(px(5. * z))
                        .border_1()
                        .border_color(t.border_strong)
                        .text_size(px(11.5 * z))
                        .text_color(t.text)
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                            cx.stop_propagation();
                            fix(event.position, window, cx);
                        })
                        .child("Fix")
                })),
        );
    }
    if let Some(helper) = card.helper.as_ref().filter(|helper| !helper.top) {
        el = el.child(div().flex_1()).child(helper_row(&helper.label, false, z, t));
    }
    let _ = Side::Left;

    match view.fresh {
        Some((generation, fade)) if !fade.is_zero() => {
            let id = ElementId::from((SharedString::from(format!("flow-card-in-{}", view.node.id)), generation as usize));
            el.with_animation(id, Animation::new(fade), |el, t| el.opacity(t)).into_any_element()
        }
        _ => el.into_any_element(),
    }
}
