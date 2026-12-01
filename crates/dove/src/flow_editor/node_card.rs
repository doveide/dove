//! A node's card on the canvas at a zoom (flock-flow-editor.png): the
//! header tinted by its palette group with its glyph, title and copies
//! badge (or, in the live view, its run-state chip); its body lines; then
//! one row per port pair with the ports' labels. The ports themselves are
//! painted over the card by the canvas (`paint::paint_port`), at the
//! anchors `geometry::card` computed, so labels and ports line up.
//!
//! A card is drawn, not interactive: the canvas hit-tests cards and ports
//! itself, so nothing here listens to the mouse.

use std::time::Duration;

use dove_agents::NodeState;
use dove_flow::model::{Node, NodeKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::geometry::{self, Card, Group, Line, Lod, Pos};
use crate::{chrome::agent_stack::flock_tile, theme::Tokens};

/// What the live view adds to a card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardRun {
    pub state: Option<NodeState>,
    /// The node's copies in this run (a swarm's tiles).
    pub copies_running: u32,
}

pub struct CardView<'a> {
    pub node: &'a Node,
    pub card: &'a Card,
    /// Top left, canvas-local screen px.
    pub screen: Pos,
    pub zoom: f32,
    pub selected: bool,
    /// Structural or environment errors on it (a red mark).
    pub errors: usize,
    pub run: Option<&'a CardRun>,
    /// Added since the editor opened: fades in once (its generation, the fade).
    pub fresh: Option<(u64, Duration)>,
}

const ICON: f32 = 18.;
const TITLE: f32 = 13.;
const BODY: f32 = 12.;
const MONO: f32 = 11.5;
const PAD_X: f32 = 10.;

/// A kind's glyph (the design's table; agents use the Flock mark tile).
pub fn kind_icon(kind: &NodeKind) -> IconName {
    match kind {
        NodeKind::Agent(_) => IconName::Sparkle,
        NodeKind::TeamLead(_) => IconName::Users,
        NodeKind::Swarm { .. } => IconName::Users,
        NodeKind::SwarmInput => IconName::ArrowRight,
        NodeKind::SwarmOutput { .. } => IconName::Flag,
        NodeKind::Branch { .. } => IconName::Split,
        NodeKind::Parallel { .. } => IconName::Columns2,
        NodeKind::WaitForAll { .. } => IconName::Merge,
        NodeKind::LoopUntil { .. } => IconName::Repeat,
        NodeKind::AskMeFirst { .. } => IconName::ShieldQuestionMark,
        NodeKind::RunCommand { .. } => IconName::SquareTerminal,
        NodeKind::RunTests { .. } => IconName::FlaskConical,
        NodeKind::Build { .. } => IconName::Hammer,
        NodeKind::Commit { .. } => IconName::GitCommitHorizontal,
        NodeKind::McpTool { .. } => IconName::Plug,
        NodeKind::OnPrompt => IconName::MessageSquare,
        NodeKind::OnPrComment { .. } => IconName::GitPullRequest,
        NodeKind::OnFileSave { .. } => IconName::Save,
        NodeKind::OnSchedule { .. } => IconName::Clock,
        NodeKind::ReportToYou(_) => IconName::Flag,
    }
}

/// A group's header tint and glyph colour.
pub fn group_colors(group: Group, t: &Tokens) -> (Hsla, Hsla) {
    let f = &t.flow;
    match group {
        Group::Agent => (f.head_agent, f.delegate),
        Group::Control => (f.head_control, f.icon_control),
        Group::Tool => (f.head_tool, f.icon_tool),
        Group::Trigger => (f.head_trigger, f.icon_trigger),
        Group::Output => (f.head_output, f.icon_output),
    }
}

/// The glyph of a kind on its tile (palette rows, the inspector's header):
/// agents and swarms the Flock mark, the rest their Lucide icon.
pub fn kind_glyph(kind: &NodeKind, size: f32, t: &Tokens) -> AnyElement {
    let group = geometry::group(kind);
    if matches!(kind, NodeKind::Agent(_) | NodeKind::Swarm { .. }) {
        return flock_tile(px(size), px(size * 0.22), t).into_any_element();
    }
    let (_, color) = group_colors(group, t);
    Icon::new(kind_icon(kind)).size(px(size * 0.9)).text_color(color).into_any_element()
}

/// A run state's chip word; `None` for idle (no chip).
pub fn state_label(state: &NodeState) -> Option<&'static str> {
    Some(match state {
        NodeState::Running => "running",
        NodeState::Done => "done",
        NodeState::Queued => "queued",
        NodeState::Waiting => "waiting",
        NodeState::NeedsYou => "needs you",
        NodeState::Failed(_) => "failed",
        NodeState::Skipped => "skipped",
        NodeState::Idle => return None,
    })
}

fn state_chip(state: &NodeState, z: f32, t: &Tokens) -> Option<Div> {
    let f = &t.flow;
    let (label, color, dot): (&str, Hsla, bool) = match state {
        NodeState::Running => ("running", f.running, true),
        NodeState::Done => ("done", f.done, false),
        NodeState::Queued => ("queued", f.queued, false),
        NodeState::Waiting => ("waiting", f.queued, true),
        NodeState::NeedsYou => ("needs you", t.warning, true),
        NodeState::Failed(_) => ("failed", f.failed, false),
        NodeState::Skipped => ("skipped", f.queued, false),
        NodeState::Idle => return None,
    };
    Some(
        h_flex()
            .flex_none()
            .h(px(18. * z))
            .px(px(7. * z))
            .gap(px(4. * z))
            .rounded_full()
            .bg(color.opacity(0.16))
            .text_size(px(11. * z))
            .text_color(color)
            .map(|chip| match state {
                NodeState::Done => chip.child(Icon::new(IconName::Check).size(px(11. * z)).text_color(color)),
                _ if dot => chip.child(div().size(px(6. * z)).rounded_full().bg(color)),
                _ => chip,
            })
            .child(label),
    )
}

fn copies_badge(copies: u16, z: f32, t: &Tokens) -> Div {
    let f = &t.flow;
    h_flex()
        .flex_none()
        .h(px(18. * z))
        .px(px(6. * z))
        .gap(px(3. * z))
        .rounded_full()
        .bg(f.badge_bg)
        .text_size(px(11. * z))
        .text_color(f.delegate)
        .child(div().size(px(6. * z)).rounded_full().bg(f.delegate))
        .child(format!("×{copies}"))
}

fn line_element(line: &Line, z: f32, t: &Tokens) -> Div {
    let f = &t.flow;
    let row = h_flex().w_full().min_w_0().h(px(line.height() * z)).px(px(PAD_X * z));
    let text = |text: &str| div().min_w_0().truncate().child(text.to_owned());
    match line {
        Line::Chip(label) => row.child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(18. * z))
                .px(px(6. * z))
                .flex()
                .items_center()
                .rounded(px(4. * z))
                .bg(f.chip_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(MONO * z))
                .text_color(t.text)
                .child(text(label)),
        ),
        Line::Muted(label) => row.text_size(px(BODY * z)).text_color(t.text_muted).child(text(label)),
        Line::Mono(label) => {
            row.font_family(t.mono_font.clone()).text_size(px(MONO * z)).text_color(t.text_secondary).child(text(label))
        }
        Line::Dim(label) => {
            row.font_family(t.mono_font.clone()).text_size(px(MONO * z)).text_color(t.line_number).child(text(label))
        }
        Line::Hint(label) => row.text_size(px(11.5 * z)).text_color(t.line_number).child(text(label)),
        Line::Progress(done, total) => {
            let share = if *total == 0 { 0. } else { *done as f32 / *total as f32 };
            row.child(
                div()
                    .w_full()
                    .h(px(3. * z))
                    .rounded_full()
                    .bg(t.border)
                    .child(div().h_full().w(relative(share.clamp(0., 1.))).rounded_full().bg(f.done)),
            )
        }
    }
}

pub fn render(view: CardView, t: &Tokens) -> AnyElement {
    let f = &t.flow;
    let z = view.zoom;
    let card = view.card;
    let kind = &view.node.kind;
    let group = geometry::group(kind);
    let (head, glyph_color) = group_colors(group, t);
    let lod = geometry::lod(z);
    let [w, h] = card.size;

    let state = view.run.and_then(|run| run.state.as_ref());
    let ring = match state {
        Some(NodeState::Running) => Some(f.running),
        Some(NodeState::Failed(_)) => Some(f.failed),
        Some(NodeState::NeedsYou) => Some(t.warning),
        _ => None,
    };
    let (border, border_w) = if view.selected {
        (f.selection, 2.)
    } else if let Some(ring) = ring {
        (ring, 1.5)
    } else if view.errors > 0 {
        (t.danger.opacity(0.8), 1.)
    } else {
        (f.node_border, 1.)
    };
    let faded = matches!(state, Some(NodeState::Queued | NodeState::Skipped));

    let mut el = v_flex()
        .absolute()
        .left(px(view.screen[0]))
        .top(px(view.screen[1]))
        .w(px(w * z))
        .h(px(h * z))
        .rounded(px(geometry::RADIUS * z))
        .bg(f.node_bg)
        .border(px(border_w))
        .border_color(border)
        .shadow(vec![f.node_shadow.clone()])
        .overflow_hidden()
        .when(faded, |el| el.opacity(0.7));

    if lod == Lod::Header {
        return el.bg(head).into_any_element();
    }

    // Header: glyph, title, badge or state.
    let glyph = if matches!(kind, NodeKind::Agent(_) | NodeKind::Swarm { .. }) {
        flock_tile(px(ICON * z), px(4. * z), t).into_any_element()
    } else {
        div()
            .flex_none()
            .size(px(ICON * z))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(kind_icon(kind)).size(px(16. * z)).text_color(glyph_color))
            .into_any_element()
    };
    let badge = match (state, kind.agent()) {
        (Some(state), _) => state_chip(state, z, t),
        (None, Some(agent)) if agent.limits.copies > 1 => Some(copies_badge(agent.limits.copies, z, t)),
        _ => None,
    };
    let header = h_flex()
        .flex_none()
        .w_full()
        .h(px(geometry::HEADER_H * z))
        .px(px(PAD_X * z))
        .gap(px(6. * z))
        .bg(head)
        .border_b_1()
        .border_color(f.node_border.opacity(0.7))
        .child(glyph)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(TITLE * z))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .child(card.title.clone()),
        )
        .children(badge);
    el = el.child(header);

    // Body lines (kept as space below the ports' zoom, so rows stay put).
    let mut body = v_flex().w_full().pt(px(geometry::BODY_PAD * z));
    // In a run, a swarm's members line leads with its copies' tiles.
    let avatars = match (kind, view.run) {
        (NodeKind::Swarm { .. }, Some(run)) if run.copies_running > 0 => run.copies_running.min(5) as usize,
        _ => 0,
    };
    for (ix, line) in card.lines.iter().enumerate() {
        body = match (lod, line) {
            (Lod::Full, Line::Muted(label)) if ix == 1 && avatars > 0 => body.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .h(px(line.height() * z))
                    .px(px(PAD_X * z))
                    .gap(px(6. * z))
                    .child(h_flex().flex_none().children((0..avatars).map(|n| {
                        flock_tile(px(14. * z), px(7. * z), t)
                            .border(px(1.))
                            .border_color(f.node_bg)
                            .when(n > 0, |tile| tile.ml(px(-4. * z)))
                    })))
                    .child(div().min_w_0().truncate().text_size(px(BODY * z)).text_color(t.text_secondary).child(label.clone())),
            ),
            (Lod::Full, _) => body.child(line_element(line, z, t)),
            _ => body.child(div().h(px(line.height() * z))),
        };
    }
    for cells in &card.rows {
        let label = |index: Option<usize>| -> AnyElement {
            match index.and_then(|ix| card.ports.get(ix)) {
                Some(slot) if lod == Lod::Full => div().min_w_0().truncate().child(slot.port.label.clone()).into_any_element(),
                _ => div().into_any_element(),
            }
        };
        body = body.child(
            h_flex()
                .w_full()
                .h(px(geometry::ROW_H * z))
                .px(px((PAD_X + 2.) * z))
                .text_size(px(BODY * z))
                .text_color(t.text_secondary)
                .child(label(cells[0]))
                .child(div().flex_1())
                .child(label(cells[1])),
        );
    }
    el = el.child(body);

    match view.fresh {
        Some((generation, fade)) if !fade.is_zero() => {
            let id = ElementId::from((SharedString::from(format!("flow-card-in-{}", view.node.id)), generation as usize));
            el.with_animation(id, Animation::new(fade), |el, t| el.opacity(t)).into_any_element()
        }
        _ => el.into_any_element(),
    }
}
