//! A thread as a row of the diff: the composer while it is written, a card
//! once it is in the review, one line once it is kept aside or closed.
//!
//! The row spans the diff's width. The card stands where the code starts,
//! in its own half side by side (the new half for a thread on the new side,
//! the old half for one on removed lines), and an elbow joins it to its
//! marker in the lane.

use dove_review::{Author, Comment, Thread, ThreadId, ThreadState, line_label};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Textarea,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ApplyCheck, COMPOSER_CONTEXT, COMPOSER_FADE, FLASH_FADE, ReviewThreads};
use crate::{
    chrome::agent_stack::flock_logo,
    motion,
    panes::diff_surface::{CODE_GAP, EDGE, LANE, NUMBER, RowRoom},
    theme::{Tokens, tokens},
};

/// A card is this wide at most.
const CARD_WIDTH: f32 = 720.;
/// Room kept right of a card narrower than that.
const CARD_MARGIN: f32 = 16.;
/// A card is this wide at least where the code starts; with less room it
/// spans the row, this far in from either side.
const CARD_NARROWEST: f32 = 240.;
const CARD_INSET: f32 = 8.;
/// A composer narrower than this says less: the lines and the agent with
/// an arrow between, its keys in tooltips.
const COMPOSER_ROOMY: f32 = 420.;
/// The slot around a card: above and below it.
const SLOT_TOP: f32 = 6.;
const SLOT_BOTTOM: f32 = 8.;
/// The marker's centre across the lane.
const MARKER_CENTRE: f32 = 13.;
/// Where the elbow meets a card: the first avatar's centre, or the middle
/// of a one-line state.
const ELBOW_CARD: f32 = 28.;
const ELBOW_LINE: f32 = 20.;
/// A one-line state is this high.
const LINE_HEIGHT: f32 = 28.;
/// The working dots breathe at this pace.
const BREATH: std::time::Duration = std::time::Duration::from_millis(1200);

/// What the field under a sent thread invites, by where the thread is.
pub(super) fn reply_placeholder(thread: &Thread) -> String {
    let name = thread.addressed_to.as_ref().map_or("the agent", |agent| agent.name.as_str());
    match thread.state {
        ThreadState::Open => format!("Add to this before {name} picks it up\u{2026}"),
        ThreadState::Working => format!("Steer {name} on this thread\u{2026}"),
        _ => format!("Reply to {name}, or say what is still wrong\u{2026}"),
    }
}

/// Where the code starts in a row (unified) and in a half (side by side).
pub(crate) const UNIFIED_CODE: f32 = LANE + 2. * NUMBER + EDGE + CODE_GAP;
pub(crate) const SPLIT_CODE: f32 = LANE + NUMBER + EDGE + CODE_GAP;

/// How a footer action looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Ghost,
    Neutral,
    Tinted,
    Primary,
}

/// An avatar: the user's letter on white; a Flock agent's (`flock`, see
/// [`ReviewThreads::is_flock_agent`]) Flock's logo, another agent's initial
/// on its colour.
pub(crate) fn avatar(author: &Author, flock: bool, size: f32, t: &Tokens) -> AnyElement {
    let (initial, fill, ink) = match author {
        Author::User => (crate::user::letter().to_string(), t.text.opacity(0.09), t.text_secondary),
        Author::Agent(_) if flock => return flock_logo(px(size), t),
        // A reviewer's in its colour, a worker's in the accent.
        Author::Agent(agent) => {
            let color = if agent.name.to_lowercase().contains("review") { t.link } else { t.accent };
            (agent.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default(), color.opacity(0.2), color)
        }
    };
    div()
        .flex_none()
        .size(px(size))
        .rounded_full()
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(size * 0.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(initial)
        .into_any_element()
}

/// A state pill: a dot and a word on the colour at 13 %.
pub(crate) fn pill(label: impl Into<SharedString>, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .py(px(1.))
        .px(px(8.))
        .gap(px(5.))
        .rounded(px(20.))
        .bg(color.opacity(0.13))
        .text_size(px(11.))
        .text_color(if color == t.text_muted { t.text_muted } else { color })
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(label.into())
}

/// A key beside a label.
pub(crate) fn hint(key: &'static str, color: Hsla, t: &Tokens) -> Div {
    div().flex_none().font_family(t.mono_font.clone()).text_size(px(10.5)).text_color(color).child(key)
}

/// A footer action: 26 high, in one of four tones, or disabled.
pub(crate) fn action(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    key: Option<&'static str>,
    tone: Tone,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (fill, hover, ink, hint_ink) = match tone {
        Tone::Ghost => (None, t.text.opacity(0.06), t.text_secondary, t.text_muted),
        Tone::Neutral => (Some(t.text.opacity(0.05)), t.text.opacity(0.09), t.text, t.text_muted),
        Tone::Tinted => (Some(t.accent.opacity(0.14)), t.accent.opacity(0.22), t.accent, t.accent.opacity(0.67)),
        Tone::Primary => (Some(t.primary), t.primary.opacity(0.85), t.on_primary, t.on_primary.opacity(0.67)),
    };
    let (ink, hint_ink) = if enabled { (ink, hint_ink) } else { (t.line_number, t.line_number) };
    h_flex()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(8.))
        .gap(px(6.))
        .rounded(px(7.))
        .text_size(px(12.))
        .text_color(ink)
        .when_some(fill.filter(|_| enabled || tone != Tone::Primary), |this, fill| this.bg(fill))
        .when(!enabled && tone == Tone::Primary, |this| this.bg(t.text.opacity(0.05)))
        .when(enabled, |this| this.cursor_pointer().hover(move |style| style.bg(hover)))
        .children(icon.map(|icon| crate::kit::icon_or_spinner(icon, 13., ink)))
        .child(label.into())
        .children(key.map(|key| hint(key, hint_ink, t)))
}

/// The comment badge of a file header or a tree row: the count, amber
/// when a thread waits for the user's check.
pub(crate) fn badge(id: impl Into<ElementId>, count: usize, to_check: bool, t: &Tokens) -> Stateful<Div> {
    let color = if to_check { t.warning } else { t.text_secondary };
    h_flex()
        .id(id)
        .flex_none()
        .h(px(18.))
        .px(px(5.))
        .gap(px(4.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|style| style.bg(t.text.opacity(0.07)))
        .text_size(px(11.))
        .text_color(color)
        .child(Icon::new(IconName::MessagesSquare).size(px(12.)))
        .child(count.to_string())
        .tooltip(move |window, cx| {
            Tooltip::new(if count == 1 {
                "1 comment thread: show it".to_string()
            } else {
                format!("{count} comment threads: show the first")
            })
            .build(window, cx)
        })
}

/// A comment's text: markdown with inline code alone, so `code` is in the
/// code font and the rest is text.
fn body_text(text: &str, t: &Tokens) -> StyledText {
    let ui = font(t.ui_font.clone());
    let mono = font(t.mono_font.clone());
    let mut shown = String::with_capacity(text.len());
    let mut runs = Vec::new();
    for (index, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        let code = index % 2 == 1;
        shown.push_str(part);
        runs.push(TextRun {
            len: part.len(),
            font: if code { mono.clone() } else { ui.clone() },
            color: t.text,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(shown).with_runs(runs)
}

/// "now", "4m", "2h", "3d" since `time`.
fn ago(time: dove_review::Timestamp) -> String {
    let now = super::now().0;
    let seconds = (now - time.0).max(0) / 1000;
    match seconds {
        0..60 => "now".to_string(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// The pill a thread's card shows.
fn state_pill(thread: &Thread, t: &Tokens) -> Option<Div> {
    if thread.outdated.is_some() && !thread.state.is_closed() {
        return Some(pill("Outdated", t.text_muted, t));
    }
    Some(match thread.state {
        ThreadState::Draft => return None,
        ThreadState::Pending => pill("Pending", t.text_secondary, t),
        ThreadState::Open => pill("Sent", t.accent, t),
        ThreadState::Working => pill("Working", t.accent, t),
        ThreadState::ToCheck => pill("To check", t.warning, t),
        ThreadState::Resolved => pill("Resolved", t.status_done, t),
        ThreadState::Dismissed => pill("Dismissed", t.text_muted, t),
        ThreadState::Applied => pill("Applied by you", t.status_done, t),
        ThreadState::Finding => {
            let color = match thread.severity {
                Some(dove_review::Severity::Blocker) => t.danger,
                Some(dove_review::Severity::Major) => t.warning,
                _ => t.text_secondary,
            };
            pill(thread.severity.map_or("Finding", severity_label), color, t)
        }
    })
}

fn severity_label(severity: dove_review::Severity) -> &'static str {
    match severity {
        dove_review::Severity::Blocker => "blocker",
        dove_review::Severity::Major => "major",
        dove_review::Severity::Minor => "minor",
    }
}

/// One comment: avatar (`flock`: its author is a Flock agent), name row
/// with time and pill, then the text.
fn comment_view(comment: &Comment, pill: Option<Div>, flock: bool, t: &Tokens) -> Div {
    let name = match &comment.author {
        Author::User => "You".to_string(),
        Author::Agent(agent) => agent.name.clone(),
    };
    h_flex().items_start().gap(px(10.)).child(avatar(&comment.author, flock, 20., t)).child(
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(4.))
            .child(
                h_flex()
                    .h(px(20.))
                    .gap(px(8.))
                    .child(div().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).text_color(t.text).child(name))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(ago(comment.time)))
                    .child(div().flex_1())
                    .children(pill),
            )
            .when(!comment.body.trim().is_empty(), |this| {
                this.child(div().text_size(px(13.)).line_height(px(19.)).child(body_text(comment.body.trim(), t)))
            }),
    )
}

/// `−3 +1`: the lines a suggestion replaces and the lines it puts there.
fn change_counts(removed: usize, added: usize, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(6.))
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .child(div().text_color(t.git_deleted).child(format!("\u{2212}{removed}")))
        .child(div().text_color(t.git_added).child(format!("+{added}")))
}

/// Replacement lines as rows: 21 high on the added tint with its mark, or
/// dimmed with a grey mark when they can no longer be applied.
fn suggestion_rows(text: &str, live: bool, t: &Tokens) -> Div {
    let lines: Vec<&str> = if text.is_empty() { Vec::new() } else { text.strip_suffix('\n').unwrap_or(text).split('\n').collect() };
    v_flex().py(px(4.)).children(lines.into_iter().map(|line| {
        h_flex()
            .h(px(21.))
            .when(live, |this| this.bg(t.git_added.opacity(0.1)))
            .child(div().flex_none().w(px(3.)).h(px(17.)).ml(px(8.)).rounded(px(1.5)).bg(if live { t.git_added } else { t.line_number }))
            .child(
                div()
                    .pl(px(9.))
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.5))
                    .text_color(if live { t.text } else { t.text_muted.opacity(0.55) })
                    .child(line.replace('\t', "    ")),
            )
    }))
}

/// The small block button: Apply, Undo, Show.
fn block_button(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: &'static str,
    key: Option<&'static str>,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.text.opacity(0.12);
    h_flex()
        .id(id)
        .flex_none()
        .h(px(20.))
        .px(px(7.))
        .gap(px(5.))
        .rounded(px(6.))
        .bg(t.text.opacity(0.07))
        .font_weight(FontWeight::MEDIUM)
        .text_size(px(11.5))
        .text_color(if enabled { t.text } else { t.line_number })
        .when(enabled, |this| this.cursor_pointer().hover(move |style| style.bg(hover)))
        .children(icon.map(|icon| Icon::new(icon).size(px(12.))))
        .child(label)
        .children(key.map(|key| div().font_family(t.mono_font.clone()).text_size(px(10.)).text_color(t.text_muted).child(key)))
}

impl ReviewThreads {
    /// How tall a thread's row is until it is measured.
    pub(super) fn estimate(&self, thread: &Thread) -> f32 {
        let slot = SLOT_TOP + SLOT_BOTTOM;
        if self.composer.as_ref().is_some_and(|composer| composer.thread == thread.id) {
            let suggestion = thread.own_suggestion().map_or(0., |suggestion| 26. + 8. + 21. * suggestion.lines().len().max(1) as f32 + 10.);
            return slot + 12. + 20. + 10. + 19. + 12. + suggestion + 36.;
        }
        if self.one_line(thread) {
            return slot + LINE_HEIGHT;
        }
        let comments = thread.comments.len() as f32 * (20. + 4. + 19. + 12.);
        let suggestion = thread.own_suggestion().map_or(0., |suggestion| 26. + 8. + 21. * suggestion.lines().len().max(1) as f32 + 12.);
        let followup = if thread.edits.is_empty() { 0. } else { 30. + 12. };
        let working = if thread.state == ThreadState::Working { 20. + 12. } else { 0. };
        slot + 12. + comments + suggestion + followup + working + 36.
    }

    /// Whether `thread` shows as one line: a draft kept aside, or a closed
    /// thread not opened.
    fn one_line(&self, thread: &Thread) -> bool {
        match thread.state {
            ThreadState::Draft => !self.composer.as_ref().is_some_and(|composer| composer.thread == thread.id),
            state => state.is_closed() && !self.opened.contains(&thread.id),
        }
    }

    /// The row of thread `id`.
    pub(super) fn card(&mut self, id: ThreadId, room: RowRoom, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(thread) = self.review.thread(id).cloned() else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let width = f32::from(room.width);
        let (cell_x, cell_width, code) = match room.seam.map(f32::from) {
            None => (0., width, UNIFIED_CODE),
            Some(seam) if thread.anchor.side == dove_review::Side::New => (seam, width - seam, SPLIT_CODE),
            Some(seam) => (0., seam - 1., SPLIT_CODE),
        };
        // Where the code starts, or the whole row when that leaves too
        // little room (a narrow diff): then no elbow, the card is under its
        // marker.
        let narrow = cell_width - code - CARD_MARGIN < CARD_NARROWEST;
        let (card_x, card_width) = if narrow {
            (cell_x + CARD_INSET, (cell_width - 2. * CARD_INSET).max(0.))
        } else {
            (cell_x + code, (cell_width - code - CARD_MARGIN).min(CARD_WIDTH))
        };
        let lane_x = cell_x + MARKER_CENTRE;
        let one_line = self.one_line(&thread);
        let (_, color) = super::lanes::marker_face(thread.marker(), &t);

        let flash = self.flash.filter(|(flashed, _)| *flashed == id).map(|(_, at)| {
            let fade = motion::duration(FLASH_FADE, cx);
            if fade.is_zero() { 0. } else { 1. - (at.elapsed().as_secs_f32() / fade.as_secs_f32()).min(1.) }
        });
        if flash.is_some_and(|flash| flash > 0.) {
            window.request_animation_frame();
        }

        let body = if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            self.composer_card(&thread, card_width, window, cx)
        } else if one_line {
            self.line_card(&thread, card_width, cx)
        } else {
            self.full_card(&thread, window, cx)
        };
        let body = match flash.filter(|flash| *flash > 0.) {
            Some(flash) => div()
                .relative()
                .child(body)
                .child(div().absolute().inset_0().rounded(px(if one_line { 8. } else { 12. })).bg(t.accent_tint.opacity(flash)))
                .into_any_element(),
            None => body,
        };
        let elbow = if one_line { ELBOW_LINE } else { ELBOW_CARD };
        // Under another thread's row on the same line, the elbow reaches up
        // past it to the marker.
        let below = f32::from(room.below);
        div()
            .id(("review-slot", id.0))
            // Presses on a card are the card's, not the diff's; the wheel
            // still scrolls the diff.
            .block_mouse_except_scroll()
            .relative()
            .w(px(width))
            .pt(px(SLOT_TOP))
            .pb(px(SLOT_BOTTOM))
            .pl(px(card_x))
            .when(!narrow, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(lane_x))
                        .top(px(-below))
                        .w(px((card_x - lane_x).max(0.)))
                        .h(px(elbow + below))
                        .border_l_1()
                        .border_b_1()
                        .rounded_bl(px(6.))
                        .border_color(color.opacity(0.5)),
                )
            })
            .child(div().w(px(card_width)).child(body))
            .into_any_element()
    }

    /// The frame of a card.
    fn frame(&self, border: Hsla, t: &Tokens) -> Div {
        v_flex().w_full().rounded(px(12.)).bg(Hsla { a: 1., ..t.popover_bg }).border_1().border_color(border).overflow_hidden()
    }

    fn footer(&self, t: &Tokens) -> Div {
        h_flex().h(px(36.)).px(px(6.)).gap(px(6.)).border_t_1().border_color(t.text.opacity(0.06))
    }

    /// The composer: who it is for, the text, the suggestion, and the
    /// ways to finish.
    fn composer_card(&mut self, thread: &Thread, width: f32, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = thread.id;
        let Some(composer) = &self.composer else {
            return div().into_any_element();
        };
        let (body, suggestion, shown) = (composer.body.clone(), composer.suggestion.clone(), composer.shown);
        let fade = motion::duration(COMPOSER_FADE, cx);
        let opacity = if fade.is_zero() { 1. } else { (shown.elapsed().as_secs_f32() / fade.as_secs_f32()).min(1.) };
        if opacity < 1. {
            window.request_animation_frame();
        }
        let empty = thread.comments.last().is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none());
        let roomy = width >= COMPOSER_ROOMY;
        let range = line_label(&thread.anchor.range);
        let agent_chip = self.agent_chip(thread, &t, cx);
        let block = suggestion.map(|input| self.suggestion_block(thread, Some(input), &t, cx));
        self.frame(t.accent_border, &t)
            .key_context(COMPOSER_CONTEXT)
            .child(
                v_flex()
                    .px(px(14.))
                    .py(px(12.))
                    .gap(px(10.))
                    .opacity(opacity)
                    .child(
                        h_flex()
                            .h(px(20.))
                            .gap(px(if roomy { 10. } else { 8. }))
                            .child(avatar(&Author::User, false, 20., &t))
                            .when(roomy, |this| this.child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Comment on")))
                            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text).child(range))
                            .when(roomy, |this| this.child(div().flex_1()))
                            .child(div().text_size(px(12.)).text_color(t.text_muted).child(if roomy { "to" } else { "\u{2192}" }))
                            .child(agent_chip),
                    )
                    .child(div().pl(px(30.)).child(Textarea::new(&body).appearance(false).xsmall().text_size(px(13.))))
                    .children(block.map(|block| div().pl(px(30.)).child(block))),
            )
            .child(
                self.footer(&t)
                    .child(
                        action(
                            ("review-suggest", id.0),
                            Some(IconName::Replace),
                            if roomy { "Suggest" } else { "" },
                            roomy.then_some("Alt S"),
                            Tone::Ghost,
                            thread.own_suggestion().is_none(),
                            &t,
                        )
                        .when(!roomy, |this| {
                            this.tooltip(|window, cx| Tooltip::new("Suggest a change to the lines (Alt S)").build(window, cx))
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.suggest(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        action(
                            ("review-send-now", id.0),
                            None,
                            "Send now",
                            roomy.then_some(concat!(crate::actions::secondary_name!(), " Enter")),
                            Tone::Neutral,
                            !empty,
                            &t,
                        )
                        .when(!roomy, |this| {
                            this.tooltip(|window, cx| {
                                Tooltip::new(concat!("Send it to the agent now (", crate::actions::secondary_name!(), " Enter)"))
                                    .build(window, cx)
                            })
                        })
                        .when(!empty, |this| {
                            this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.send_now(id, window, cx)))
                        }),
                    )
                    .child(
                        action(
                            ("review-add", id.0),
                            None,
                            if roomy { "Add to review" } else { "Add" },
                            roomy.then_some("Enter"),
                            Tone::Primary,
                            !empty,
                            &t,
                        )
                        .when(!roomy, |this| this.tooltip(|window, cx| Tooltip::new("Add to the review (Enter)").build(window, cx)))
                        .when(!empty, |this| {
                            this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.add_to_review(id, window, cx)))
                        }),
                    ),
            )
            .into_any_element()
    }

    /// "to Worker ⌄": the agent the comment goes to, and the others.
    fn agent_chip(&self, thread: &Thread, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let id = thread.id;
        let name = thread.addressed_to.as_ref().map_or_else(|| "nobody yet".to_string(), |agent| agent.name.clone());
        let chosen = thread.addressed_to.clone();
        let agents = self.agents(&thread.anchor.path, cx);
        let weak = cx.weak_entity();
        let author = thread.addressed_to.clone().map_or(Author::User, Author::Agent);
        let flock = self.is_flock_agent(&author, cx);
        Button::new(("review-agent", id.0))
            .ghost()
            .xsmall()
            .tab_stop(false)
            .child(
                h_flex()
                    .gap(px(5.))
                    .child(avatar(&author, flock, 14., t))
                    .child(div().font_weight(FontWeight::MEDIUM).text_size(px(11.5)).child(name))
                    .child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(t.text_muted)),
            )
            .dropdown_menu(move |mut menu, _, _| {
                let mut section = "";
                for (agent, heading) in &agents {
                    if *heading != section {
                        section = heading;
                        menu = menu.label(*heading);
                    }
                    let (weak, agent) = (weak.clone(), agent.clone());
                    let checked = chosen.as_ref().is_some_and(|chosen| chosen.id == agent.id);
                    menu = menu.item(PopupMenuItem::new(agent.name.clone()).checked(checked).on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| this.address_to(id, agent.clone(), cx));
                    }));
                }
                menu.min_w(px(240.))
            })
            .into_any_element()
    }

    /// A suggestion and what can be done with it: Apply, Undo, or why not.
    fn suggestion_block(
        &mut self,
        thread: &Thread,
        input: Option<Entity<gpui_kit::component::input::TextareaState>>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = thread.id;
        let check = self.check(id, cx);
        let replacement = thread.own_suggestion().map(|suggestion| suggestion.text.clone()).unwrap_or_default();
        let added = if replacement.is_empty() { 0 } else { replacement.strip_suffix('\n').unwrap_or(&replacement).split('\n').count() };
        let was = thread.applied.as_ref().map_or_else(|| thread.anchor.range.clone(), |applied| applied.was.clone());
        let removed = was.len();
        let editing = input.is_some();
        let (live, header) = match &check {
            ApplyCheck::Applied(undo) => {
                let can_undo = undo.is_ok();
                let tip: SharedString = match undo {
                    Ok(()) => "Put the lines back as they were".into(),
                    Err(_) => "The lines changed since they were applied".into(),
                };
                let header = h_flex()
                    .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.status_done))
                    .child(div().text_color(t.status_done).child("Applied by you"))
                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(format!(
                        "{} \u{2192} {}",
                        line_label(&was),
                        line_label(&thread.anchor.range)
                    )))
                    .child(div().flex_1())
                    .child(change_counts(removed, added, t))
                    .child(
                        block_button(("review-undo-apply", id.0), Some(IconName::Undo2), "Undo", None, can_undo, t)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .when(can_undo, |this| {
                                this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.undo_apply(id, window, cx)))
                            }),
                    );
                (true, header)
            }
            ApplyCheck::Changed(_) => {
                let changed = thread
                    .outdated
                    .as_ref()
                    .map_or_else(|| "changed since".to_string(), |outdated| format!("changed in edit {}", outdated.edit));
                let header = h_flex()
                    .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.warning))
                    .child(div().text_color(t.warning).child("Can't apply"))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(line_label(&thread.anchor.range)),
                    )
                    .child(div().text_color(t.text_muted).child(changed))
                    .child(div().flex_1());
                (false, header)
            }
            ApplyCheck::Ready | ApplyCheck::Unavailable(_) => {
                let why = match &check {
                    ApplyCheck::Unavailable(why) => Some(why.clone()),
                    _ => None,
                };
                let ready = why.is_none();
                let header = h_flex()
                    .child(Icon::new(IconName::Replace).size(px(12.)).text_color(t.text_muted))
                    .child(div().text_color(t.text_secondary).child("Suggestion"))
                    .child(div().text_color(t.text_muted).child("replaces"))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_secondary)
                            .child(line_label(&thread.anchor.range)),
                    )
                    .child(div().flex_1())
                    .child(change_counts(removed, added, t))
                    .child(
                        block_button(
                            ("review-apply", id.0),
                            None,
                            "Apply",
                            Some(concat!(crate::actions::secondary_name!(), " Alt Enter")),
                            ready,
                            t,
                        )
                        .tooltip(move |window, cx| {
                            Tooltip::new(why.clone().unwrap_or_else(|| "Write it into the file yourself, as your own edit".into()))
                                .build(window, cx)
                        })
                        .when(ready, |this| this.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.apply(id, window, cx)))),
                    )
                    .when(editing, |this| {
                        this.child(
                            div()
                                .id(("review-remove-suggestion", id.0))
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(|style| style.bg(t.text.opacity(0.08)))
                                .child(Icon::new(IconName::X).size(px(12.)).text_color(t.text_muted))
                                .tooltip(|window, cx| Tooltip::new("Take the suggestion out").build(window, cx))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.remove_suggestion(id, window, cx))),
                        )
                    });
                (true, header)
            }
        };
        let rows = match input {
            Some(input) => h_flex()
                .bg(t.git_added.opacity(0.1))
                .py(px(2.))
                .child(div().flex_none().w(px(3.)).h(px(17.)).ml(px(8.)).rounded(px(1.5)).bg(t.git_added))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(9.))
                        .child(Textarea::new(&input).appearance(false).xsmall().font_family(t.mono_font.clone()).text_size(px(12.5))),
                )
                .into_any_element(),
            None => suggestion_rows(&replacement, live, t).into_any_element(),
        };
        v_flex()
            .rounded(px(8.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.text.opacity(0.07))
            .overflow_hidden()
            .child(header.h(px(26.)).px(px(8.)).gap(px(8.)).text_size(px(11.5)))
            .child(rows)
    }

    /// The whole card of a thread that is not being written.
    fn full_card(&mut self, thread: &Thread, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = thread.id;
        let pill = state_pill(thread, &t).map(|pill| match thread.state {
            // A finding names its lines and says what it is.
            ThreadState::Finding => h_flex()
                .gap(px(6.))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(line_label(&thread.anchor.range)),
                )
                .child(
                    div().px(px(6.)).rounded(px(5.)).bg(t.text.opacity(0.06)).text_size(px(11.)).text_color(t.text_muted).child("finding"),
                )
                .child(pill),
            _ => pill,
        });
        let mut comments = thread.comments.iter();
        let first = comments.next().map(|comment| comment_view(comment, pill, self.is_flock_agent(&comment.author, cx), &t));
        let mut rest: Vec<Div> =
            comments.map(|comment| comment_view(comment, None, self.is_flock_agent(&comment.author, cx), &t)).collect();
        // The edits that answered sit under the agent's last answer, not
        // under a reply of yours that came after it.
        if let Some(followup) = self.followup(thread, &t, cx) {
            let answer = thread
                .comments
                .iter()
                .rposition(|comment| !matches!(comment.author, Author::User))
                .unwrap_or(thread.comments.len().saturating_sub(1));
            rest.insert(answer.min(rest.len()), div().pl(px(30.)).child(followup));
        }
        let working = (thread.state == ThreadState::Working).then(|| self.working_line(thread, &t, cx)).flatten();
        let block = thread.own_suggestion().is_some().then(|| self.suggestion_block(thread, None, &t, cx));
        // What the thread was written on, when its lines changed under it.
        let written = thread.outdated.as_ref().filter(|_| !thread.state.is_closed()).map(|outdated| {
            v_flex()
                .rounded(px(8.))
                .bg(t.well_bg)
                .border_1()
                .border_color(t.text.opacity(0.07))
                .child(
                    h_flex()
                        .h(px(26.))
                        .px(px(8.))
                        .gap(px(6.))
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(Icon::new(IconName::FileClock).size(px(12.)))
                        .child("Written on")
                        .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_secondary).child(line_label(
                            &if outdated.written_on.is_empty() {
                                // Saved before the lines were kept: where it sits.
                                thread.anchor.range.start..thread.anchor.range.start + thread.anchor.lines().len().max(1)
                            } else {
                                outdated.written_on.clone()
                            },
                        )))
                        .child(format!("before edit {} changed it", outdated.edit)),
                )
                .child(v_flex().pb(px(6.)).children(thread.anchor.text.split('\n').map(|line| {
                    div()
                        .h(px(19.))
                        .px(px(10.))
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(line.replace('\t', "    "))
                })))
        });
        let footer = self.card_footer(thread, &t, window, cx);
        let mut frame = if thread.state == ThreadState::Working {
            // The agent is at it: the Flock worker card's border and glow.
            let mut frame = self.frame(t.accent.opacity(0.67), &t).shadow(vec![BoxShadow {
                color: t.accent.opacity(0.25),
                offset: point(px(0.), px(0.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
                inset: false,
            }]);
            let width = Some(AbsoluteLength::Pixels(px(1.5)));
            let edges = &mut frame.style().border_widths;
            (edges.top, edges.right, edges.bottom, edges.left) = (width, width, width, width);
            frame
        } else {
            self.frame(t.text.opacity(0.08), &t)
        };
        frame = frame.child(
            v_flex()
                .px(px(14.))
                .py(px(12.))
                .gap(px(12.))
                .children(first)
                .children(rest)
                .children(working)
                .children(written.map(|written| div().pl(px(30.)).child(written)))
                .children(block.map(|block| div().pl(px(30.)).child(block)))
                .when(thread.state.is_closed(), |this| {
                    this.child(
                        h_flex().pl(px(30.)).child(
                            action(("review-collapse", id.0), Some(IconName::ChevronUp), "Show as one line", None, Tone::Ghost, true, &t)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_thread(id, window, cx))),
                        ),
                    )
                }),
        );
        frame.children(footer).into_any_element()
    }

    /// The edits that answered the thread: "Edit 3 gutter.rs +1 −3 ·
    /// settings.rs +6 −1  View edit", which opens those edits' own diff.
    fn followup(&self, thread: &Thread, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let mut numbers: Vec<usize> = thread.edits.iter().map(|&edit| edit as usize).collect();
        numbers.sort_unstable();
        numbers.dedup();
        let (&first, &last) = (numbers.first()?, numbers.last()?);
        let label = match numbers.as_slice() {
            [one] => format!("Edit {one}"),
            _ if last - first + 1 == numbers.len() => format!("Edits {first}\u{2013}{last}"),
            _ => format!("Edits {}", numbers.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")),
        };
        let files = self.set.read(cx).edit_files(&numbers, cx);
        let viewable = !files.is_empty();
        let id = thread.id;
        let mut row = h_flex()
            .h(px(30.))
            .px(px(9.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.well_bg)
            .border_1()
            .border_color(t.text.opacity(0.07))
            .text_size(px(12.))
            .child(Icon::new(IconName::FileDiff).size(px(13.)).text_color(t.accent))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(label));
        for (ix, (path, added, removed)) in files.into_iter().enumerate() {
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            if ix > 0 {
                row = row.child(div().text_color(t.text_muted).child("\u{b7}"));
            }
            row = row.child(
                h_flex()
                    .flex_none()
                    .gap(px(6.))
                    .child(div().text_color(t.text_secondary).child(name))
                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.git_added).child(format!("+{added}")))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.git_deleted)
                            .child(format!("\u{2212}{removed}")),
                    ),
            );
        }
        row = row.child(div().flex_1());
        if viewable {
            row = row.child(
                h_flex()
                    .id(("review-view-edit", id.0))
                    .flex_none()
                    .gap(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(t.accent)
                    .hover(|style| style.text_color(t.text))
                    .child("View edit")
                    .child(Icon::new(IconName::ArrowUpRight).size(px(12.)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.view_edits(first, last, cx))),
            );
        }
        Some(row)
    }

    /// "Worker ••• editing settings.rs  0:12  Stop": what the agent is
    /// doing on the thread.
    fn working_line(&self, thread: &Thread, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let id = thread.id;
        let agent = thread.addressed_to.clone()?;
        let doc = self.doc.read(cx);
        let flight = doc.flight_of(id);
        let activity = flight.and_then(|flight| flight.activity(cx)).unwrap_or_else(|| "working".to_string());
        let since = flight.and_then(|flight| flight.working);
        let stoppable = flight.is_some_and(|flight| flight.stoppable());
        let breathe = motion::duration(BREATH, cx);
        let loops = !breathe.is_zero() && motion::pace(cx) != motion::Pace::Fast;
        let dots = h_flex().flex_none().gap(px(3.)).children((0..3).map(|ix| {
            let dot = div().size(px(4.)).rounded_full().bg(t.accent);
            if loops {
                dot.with_animation(("review-working-dot", id.0 * 3 + ix), Animation::new(breathe).repeat(), move |dot, phase| {
                    let phase = (phase - ix as f32 / 6.).rem_euclid(1.);
                    dot.opacity(0.35 + 0.65 * (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()))
                })
                .into_any_element()
            } else {
                dot.into_any_element()
            }
        }));
        Some(
            h_flex()
                .h(px(20.))
                .gap(px(10.))
                .child({
                    let author = Author::Agent(agent.clone());
                    avatar(&author, self.is_flock_agent(&author, cx), 20., t)
                })
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child(agent.name.clone()))
                .child(dots)
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(activity))
                .children(since.map(|since| {
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(super::bar::clock(since))
                }))
                .when(stoppable, |this| {
                    this.child(
                        action(("review-stop", id.0), Some(IconName::Square), "Stop", None, Tone::Neutral, true, t)
                            .tooltip(|window, cx| Tooltip::new("Stop the agent's turn; the thread waits for it again").build(window, cx))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.stop_agent(id, cx))),
                    )
                }),
        )
    }

    /// The field under a thread the agent has, or answered: words (and
    /// attachments) for it, sent at once.
    fn reply_row(&mut self, thread: &Thread, resolvable: bool, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let id = thread.id;
        let input = self.reply_field(id, reply_placeholder(thread), window, cx);
        let tip: SharedString =
            if resolvable { "Close the thread: the answer is right".into() } else { "Resolve once the agent has answered".into() };
        h_flex()
            .min_h(px(36.))
            .pl(px(12.))
            .pr(px(6.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.text.opacity(0.06))
            .key_context(COMPOSER_CONTEXT)
            .child(div().flex_1().min_w_0().py(px(4.)).child(input))
            .child(
                action(("review-resolve", id.0), Some(IconName::Check), "Resolve", Some("Alt R"), Tone::Tinted, resolvable, t)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .when(resolvable, |this| this.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_resolved(id, cx)))),
            )
    }

    /// The actions under a card, by its state.
    fn card_footer(&mut self, thread: &Thread, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let id = thread.id;
        let outdated = thread.outdated.as_ref().filter(|_| !thread.state.is_closed());
        let resolve = |t: &Tokens, cx: &mut Context<Self>| {
            action(("review-resolve", id.0), Some(IconName::Check), "Resolve", Some("Alt R"), Tone::Tinted, true, t)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_resolved(id, cx)))
        };
        if let Some(outdated) = outdated {
            let to = line_label(&outdated.move_to);
            return Some(
                self.footer(t)
                    .child(
                        action(("review-move", id.0), Some(IconName::LocateFixed), format!("Move to {to}"), None, Tone::Ghost, true, t)
                            .tooltip(|window, cx| Tooltip::new("Put the comment on the lines that hold its text now").build(window, cx))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.move_to_match(id, cx))),
                    )
                    .child(div().flex_1())
                    .child(resolve(t, cx)),
            );
        }
        match thread.state {
            ThreadState::Pending => Some(
                self.footer(t)
                    .child(
                        action(("review-edit", id.0), Some(IconName::Pencil), "Edit", Some("R"), Tone::Ghost, true, t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.edit_pending(id, window, cx))),
                    )
                    .child(
                        action(("review-remove", id.0), Some(IconName::Trash), "Remove", None, Tone::Ghost, true, t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.discard(id, window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        action(("review-send-now", id.0), None, "Send now", None, Tone::Neutral, true, t)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.send_now(id, window, cx))),
                    ),
            ),
            ThreadState::Open | ThreadState::Working => Some(self.reply_row(thread, false, t, window, cx)),
            ThreadState::ToCheck => Some(self.reply_row(thread, true, t, window, cx)),
            ThreadState::Finding => {
                let to = self.address(Some(&thread.anchor.path), cx);
                Some(
                    self.footer(t)
                        .child(
                            action(
                                ("review-send-finding", id.0),
                                Some(IconName::Send),
                                format!("Send to {}", to.name),
                                None,
                                Tone::Tinted,
                                true,
                                t,
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.send_finding(id, cx))),
                        )
                        .child(
                            action(("review-add-finding", id.0), Some(IconName::Plus), "Add to review", None, Tone::Ghost, true, t)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_finding(id, cx))),
                        )
                        .child(div().flex_1())
                        .child(
                            action(("review-dismiss", id.0), Some(IconName::X), "Dismiss", None, Tone::Ghost, true, t)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.dismiss(id, cx))),
                        ),
                )
            }
            ThreadState::Resolved | ThreadState::Dismissed => Some(
                self.footer(t).child(div().flex_1()).child(
                    action(("review-reopen", id.0), Some(IconName::RotateCcw), "Reopen", Some("Alt R"), Tone::Ghost, true, t)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_resolved(id, cx))),
                ),
            ),
            ThreadState::Applied => {
                let applied = thread.applied.as_ref()?;
                let file = thread.anchor.path.rsplit('/').next().unwrap_or(&thread.anchor.path).to_string();
                let told =
                    thread.addressed_to.as_ref().map_or_else(String::new, |agent| format!("{} is told with your next review", agent.name));
                Some(
                    self.footer(t)
                        .px(px(14.))
                        .text_size(px(12.))
                        .child(Icon::new(IconName::FileDiff).size(px(13.)).text_color(t.text_secondary))
                        .child(div().font_weight(FontWeight::MEDIUM).child(format!("Edit {} \u{b7} you", applied.edit)))
                        .child(div().text_color(t.text_secondary).child(file))
                        .child(change_counts(applied.was.len(), thread.anchor.range.len(), t))
                        .when(!told.is_empty(), |this| {
                            this.child(
                                div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!("\u{b7} {told}")),
                            )
                        }),
                )
            }
            ThreadState::Draft => None,
        }
    }

    /// A thread as one line: a kept draft, or a closed thread.
    fn line_card(&mut self, thread: &Thread, _: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = thread.id;
        let text = thread.first_line().to_string();
        let replies = thread.comments.len().saturating_sub(1);
        let (icon, color, label) = match thread.state {
            ThreadState::Draft => (IconName::MessageSquareText, t.accent, "Draft"),
            ThreadState::Applied => (IconName::CircleCheck, t.status_done, "Applied"),
            ThreadState::Dismissed => (IconName::CircleCheck, t.text_muted, "Dismissed"),
            _ => (IconName::CircleCheck, t.status_done, "Resolved"),
        };
        let row = h_flex()
            .id(("review-line", id.0))
            .h(px(LINE_HEIGHT))
            .px(px(9.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.text.opacity(0.03))
            .border_1()
            .border_color(t.text.opacity(0.07))
            .text_size(px(12.))
            .child(Icon::new(icon).size(px(13.)).text_color(color))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(color).child(label))
            // Who wrote the thread: a dismissed finding is the reviewer's.
            .when(thread.state != ThreadState::Applied, |this| {
                let author = thread.comments.first().map_or(&Author::User, |comment| &comment.author);
                this.child(avatar(author, self.is_flock_agent(author, cx), 16., &t))
            })
            .child(div().flex_1().min_w_0().truncate().text_color(t.text_secondary).child(text));
        let row = match thread.state {
            ThreadState::Draft => row
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(line_label(&thread.anchor.range)),
                )
                .child(
                    div()
                        .id(("review-continue", id.0))
                        .flex_none()
                        .px(px(4.))
                        .cursor_pointer()
                        .text_color(t.accent)
                        .hover(|style| style.text_color(t.text))
                        .child("Continue")
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.continue_draft(id, window, cx);
                        })),
                )
                .child(
                    div()
                        .id(("review-discard", id.0))
                        .flex_none()
                        .px(px(4.))
                        .cursor_pointer()
                        .text_color(t.text_muted)
                        .hover(|style| style.text_color(t.text))
                        .child("Discard")
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.discard(id, window, cx);
                        })),
                ),
            ThreadState::Applied => {
                let was = thread.applied.as_ref().map_or_else(|| thread.anchor.range.clone(), |applied| applied.was.clone());
                let can_undo = matches!(self.check(id, cx), ApplyCheck::Applied(Ok(())));
                row.child(
                    div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("You replaced {}", line_label(&was))),
                )
                .child(
                    div()
                        .id(("review-line-undo", id.0))
                        .flex_none()
                        .px(px(4.))
                        .text_color(if can_undo { t.text_secondary } else { t.line_number })
                        .when(can_undo, |this| {
                            this.cursor_pointer().hover(|style| style.text_color(t.text)).on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.undo_apply(id, window, cx);
                                },
                            ))
                        })
                        .child("Undo"),
                )
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_thread(id, window, cx)))
            }
            _ => row
                .when(replies > 0, |this| {
                    this.child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(if replies == 1 {
                        "1 reply".to_string()
                    } else {
                        format!("{replies} replies")
                    }))
                })
                .child(Icon::new(IconName::ChevronDown).size(px(12.)).text_color(t.text_muted))
                .cursor_pointer()
                .hover(|style| style.bg(t.text.opacity(0.05)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open_thread(id, window, cx))),
        };
        row.into_any_element()
    }
}
