//! Drawing the composer, sized and coloured as the frames are (explicit
//! px, colours from [`Tokens`]).

use std::{f32::consts::PI, time::Duration};

use dove_agent::ApprovalMode;
use dove_agents::{ApprovalKind, GUARD_CHANGE, GUARD_CONTINUE, GUARD_STOP};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, Textarea},
    kbd::Kbd,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ApprovalView, COMPOSER_CONTEXT, Chip, Composer, ComposerEvent, Delivery, FlowPill, ModelPill, SteerBox, keys, queued_note,
    ring, sent_note, state_name, voice,
};
use crate::{
    motion,
    panes::{SELECT_EASE, ease, ease_id, file_icon, mix},
    theme::{Tokens, tokens},
};

/// How long queued rows and the approval dock take to rise in.
const ENTER: Duration = Duration::from_millis(200);
/// The context card's fade.
const TIP_FADE: Duration = Duration::from_millis(120);
/// One breath of the recording dot.
const PULSE: Duration = Duration::from_millis(1400);

/// The approval modes, as the segmented control labels them.
const MODES: [(ApprovalMode, &str, &str); 3] = [
    (ApprovalMode::AlwaysAsk, "Ask", "Ask before edits and commands"),
    (ApprovalMode::Write, "Edit", "Edit freely; ask before commands"),
    (ApprovalMode::Yolo, "Auto", "Never ask"),
];

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        self.sync_keys(window, cx);
        let focus = self.focus.clone();
        let root = v_flex()
            .w_full()
            .key_context(COMPOSER_CONTEXT)
            .when(self.dictation.is_some(), |this| this.track_focus(&focus))
            .capture_action(cx.listener(Self::paste))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed));
        let mentions = self.render_mentions(&t, cx);
        if let Some(look) = self.steer_box {
            let card = self.render_steer(look, &t, cx);
            return root.gap(px(6. * look.scale)).children(mentions).child(card);
        }
        let sent = self.render_sent(&t, cx);
        let queue = self.render_queue(&t, cx);
        let approval = self.approval.clone().map(|approval| self.render_approval(&approval, &t, cx));
        let card = self.render_card(&t, window, cx);
        let tip = self.render_tip(&t, cx);
        root.gap(px(8.))
            .children(mentions)
            .children(sent)
            .children(queue)
            .children(approval)
            .child(card)
            .children(tip)
    }
}

/// A 28px square button of the bar.
fn square(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(9.))
}

/// A 22px icon button of a queued row.
fn row_button(id: impl Into<ElementId>, icon: IconName, t: &Tokens) -> Stateful<Div> {
    let hover = t.pill_bg;
    div()
        .id(id)
        .size(px(22.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(Icon::new(icon).size(px(12.)).text_color(t.text_muted))
}

/// A rise-and-fade entrance over [`ENTER`], or none without motion.
fn rise_in<E: IntoElement + Styled + 'static>(element: E, id: ElementId, cx: &App) -> AnyElement {
    let enter = motion::duration(ENTER, cx);
    if enter.is_zero() {
        return element.into_any_element();
    }
    element
        .with_animation(id, Animation::new(enter), |element, t| {
            let eased = 1. - (1. - t).powi(3);
            element.opacity(eased).top(px(6. * (1. - eased)))
        })
        .into_any_element()
}

/// A waiting message's state, as a pill in the state's colour: queued in
/// the link's, steering in the working colour behind a dot that breathes,
/// delivered in the done colour behind a tick, not read in the colour of
/// what needs you.
fn state_pill(state: Delivery, t: &Tokens, cx: &App) -> Div {
    let color = match state {
        Delivery::Queued => t.link,
        Delivery::Steering => t.accent,
        Delivery::Delivered => t.status_done,
        Delivery::Unread => t.warning,
    };
    let mark = match state {
        Delivery::Queued | Delivery::Unread => None,
        Delivery::Steering => {
            let dot = div().flex_none().size(px(5.)).rounded_full().bg(color);
            let pulse = motion::duration(PULSE, cx);
            Some(if pulse.is_zero() {
                dot.into_any_element()
            } else {
                dot.with_animation("composer-steering", Animation::new(pulse).repeat(), |dot, t| {
                    dot.opacity(0.45 + 0.55 * (t * PI).cos().abs())
                })
                .into_any_element()
            })
        }
        Delivery::Delivered => Some(Icon::new(IconName::Check).size(px(10.)).text_color(color).into_any_element()),
    };
    h_flex()
        .flex_none()
        .gap(px(4.))
        .px(px(7.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.14))
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .children(mark)
        .child(state_name(state))
}

/// A waiting message's row: its state, then, in what room the row has
/// left, its first line, how many files go with it (beside a text) and
/// what it waits for. In a narrow block the note gives way before the
/// message does. A queued prompt's buttons follow.
fn waiting_row(
    id: impl Into<ElementId>,
    state: Delivery,
    label: SharedString,
    files: usize,
    note: &'static str,
    t: &Tokens,
    cx: &App,
) -> Stateful<Div> {
    let said = h_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(t.text_secondary)
                .child(label),
        )
        .when(files > 0, |said| {
            said.child(
                h_flex()
                    .flex_none()
                    .gap(px(3.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(Icon::new(IconName::Paperclip).size(px(11.)).text_color(t.text_muted))
                    .child(SharedString::from(files.to_string())),
            )
        })
        .child(
            div()
                .min_w_0()
                .flex_shrink(100.)
                .truncate()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(note),
        );
    h_flex()
        .id(id)
        .relative()
        .w_full()
        .gap(px(8.))
        .py(px(6.))
        .pl(px(12.))
        .pr(px(8.))
        .rounded(px(10.))
        .bg(t.pill_bg.opacity(0.6))
        .border_1()
        .border_color(t.border_strong)
        .child(state_pill(state, t, cx))
        .child(said)
}

impl Composer {
    /// The messages handed to the agent while it worked, oldest first: a
    /// steer the loop has not taken yet, then delivered until the agent
    /// goes on, or not read when the turn ended first. They are sent:
    /// nothing takes them back.
    fn render_sent(&self, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.sent
            .iter()
            .zip(&self.sent_labels)
            .enumerate()
            .map(|(ix, (sent, label))| {
                let files = if sent.text.trim().is_empty() { 0 } else { sent.attachments };
                let note = sent_note(sent.state, sent.route, self.steer_waits_for_tool);
                let row = waiting_row(("composer-sent", ix), sent.state, label.clone(), files, note, t, cx);
                rise_in(row, ElementId::NamedInteger("composer-sent-in".into(), ix as u64), cx)
            })
            .collect()
    }

    /// Queued prompts, oldest first (`…-v2-background-dusk.png`).
    fn render_queue(&self, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let compacting = self.compacting.is_some();
        self.queue
            .iter()
            .zip(&self.queue_labels)
            .enumerate()
            .map(|(ix, (prompt, label))| {
                let note = queued_note(ix, self.busy, compacting);
                let files = if prompt.text.trim().is_empty() { 0 } else { prompt.attachments.len() };
                let border_strong = t.border_strong;
                let hover = t.hover_bg;
                let send_now = div()
                    .id(("composer-queued-send", ix))
                    .flex_none()
                    .px(px(9.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(border_strong)
                    .text_size(px(11.5))
                    .text_color(t.text)
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover))
                    .child("Send now")
                    .managed_tooltip(|window, cx| Tooltip::new("Steer it into the running turn").build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.send_queued_now(ix, cx)));
                let row = waiting_row(("composer-queued", ix), Delivery::Queued, label.clone(), files, note, t, cx)
                    .child(send_now)
                    .child(
                        row_button(("composer-queued-edit", ix), IconName::Pencil, t)
                            .managed_tooltip(|window, cx| Tooltip::new("Edit").build(window, cx))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.edit_queued(ix, window, cx)
                            })),
                    )
                    .child(
                        row_button(("composer-queued-remove", ix), IconName::X, t)
                            .managed_tooltip(|window, cx| Tooltip::new("Remove").build(window, cx))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_queued(ix, cx))),
                    );
                rise_in(row, ElementId::NamedInteger("composer-queued-in".into(), ix as u64), cx)
            })
            .collect()
    }

    /// The approval dock: who asks, what, the command in mono, and the
    /// options, the first allow marked with ⏎.
    fn render_approval(&self, approval: &ApprovalView, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if let Some(guard) = &approval.guard {
            return self.render_guard_pause(approval, guard.clone(), t, cx);
        }
        if approval.options.iter().any(|option| matches!(option.kind, ApprovalKind::Pick | ApprovalKind::Typed)) {
            return self.render_question(approval, t, cx);
        }
        let primary = keys::allow_option(&approval.options);
        let buttons = approval.options.iter().enumerate().map(|(ix, option)| {
            let label = SharedString::from(option.label.clone());
            let button = div()
                .id(("composer-approval-option", ix))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(8.))
                .text_size(px(12.))
                .cursor_pointer();
            let hover = t.hover_bg;
            let danger = t.danger;
            let button = if Some(ix) == primary {
                button
                    .bg(t.primary)
                    .text_color(t.on_primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|this| this.opacity(0.9))
                    .child(label)
                    .child(Icon::new(IconName::CornerDownLeft).size(px(11.)).text_color(t.on_primary))
            } else if matches!(option.kind, ApprovalKind::RejectOnce | ApprovalKind::RejectAlways) {
                button
                    .text_color(t.text_muted)
                    .hover(move |this| this.text_color(danger))
                    .child(label)
            } else {
                button
                    .border_1()
                    .border_color(t.border_strong)
                    .text_color(t.text)
                    .hover(move |this| this.bg(hover))
                    .child(label)
            };
            button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(Some(ix), cx)))
        });
        let dock = h_flex()
            .id("composer-approval")
            .relative()
            .w_full()
            .gap(px(10.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(12.))
            .bg(t.warning.opacity(0.08))
            .border_1()
            .border_color(t.warning.opacity(0.333))
            .child(Icon::new(IconName::ShieldCheck).size(px(14.)).text_color(t.warning))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(6.))
                            .text_size(px(12.))
                            .when_some(approval.agent.clone(), |row, agent| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(agent),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if approval.agent.is_some() { t.text_secondary } else { t.text })
                                    .child(approval.title.clone()),
                            ),
                    )
                    .when_some(approval.detail.clone(), |column, detail| {
                        column.child(
                            div()
                                .id("composer-approval-detail")
                                .max_h(px(96.))
                                .overflow_y_scroll()
                                .font_family(t.mono_font.clone())
                                .text_size(px(12.))
                                .text_color(t.text)
                                .child(detail),
                        )
                    }),
            )
            .child(h_flex().flex_none().gap(px(10.)).children(buttons));
        rise_in(dock, ElementId::Name(SharedString::from(approval.id.clone())), cx)
    }

    /// An `ask` question that takes several options or the user's own
    /// words: the question, what its options mean, then its choices (sent
    /// at once), ticks with Send, "Other…" (a field: Enter sends, Esc
    /// closes) and Dismiss.
    fn render_question(&self, approval: &ApprovalView, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let accent = t.accent;
        let hover = t.hover_bg;
        let danger = t.danger;
        let base = |id: ElementId| {
            div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(8.))
                .text_size(px(12.))
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(move |style| style.border_color(accent))
        };
        let typing = self.direction.as_ref().map(|(field, _)| field.clone());
        let several = approval.options.iter().any(|option| option.kind == ApprovalKind::Pick);
        let mut buttons: Vec<AnyElement> = Vec::new();
        for (ix, option) in approval.options.iter().enumerate() {
            let id = ElementId::NamedInteger("composer-question-option".into(), ix as u64);
            let label = SharedString::from(option.label.clone());
            let button = match option.kind {
                ApprovalKind::Pick => {
                    let ticked = self.picked.contains(&option.id);
                    let option_id = option.id.clone();
                    base(id)
                        .border_1()
                        .border_color(if ticked { t.accent } else { t.border_strong })
                        .text_color(t.text)
                        .hover(move |style| style.bg(hover))
                        .child(Icon::new(if ticked { IconName::CircleCheck } else { IconName::Circle }).size(px(12.)).text_color(if ticked {
                            t.accent
                        } else {
                            t.text_muted
                        }))
                        .child(label)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_pick(option_id.clone(), cx)))
                }
                ApprovalKind::Typed if typing.is_some() => continue,
                ApprovalKind::Typed => base(id)
                    .border_1()
                    .border_color(t.border_strong)
                    .text_color(t.text_secondary)
                    .hover(move |style| style.bg(hover))
                    .child(label)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_direction(window, cx))),
                ApprovalKind::RejectOnce | ApprovalKind::RejectAlways => base(id)
                    .text_color(t.text_muted)
                    .hover(move |style| style.text_color(danger))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(Some(ix), cx))),
                _ => base(id)
                    .border_1()
                    .border_color(t.border_strong)
                    .text_color(t.text)
                    .hover(move |style| style.bg(hover))
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(Some(ix), cx))),
            };
            buttons.push(button.into_any_element());
        }
        if several && typing.is_none() {
            let ready = !self.picked.is_empty();
            let send = base("composer-question-send".into())
                .bg(t.primary)
                .text_color(t.on_primary)
                .font_weight(FontWeight::SEMIBOLD)
                .when(!ready, |button| button.opacity(0.5).cursor_default())
                .when(ready, |button| button.hover(|style| style.opacity(0.9)))
                .child("Send")
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_picked(window, cx)));
            buttons.push(send.into_any_element());
        }
        let field = typing.map(|field| {
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(t.panel_bg)
                        .border_1()
                        .border_color(t.accent_border)
                        .child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
                .child(
                    base("composer-question-answer".into())
                        .bg(t.primary)
                        .text_color(t.on_primary)
                        .font_weight(FontWeight::SEMIBOLD)
                        .hover(|style| style.opacity(0.9))
                        .child("Send")
                        .child(Icon::new(IconName::CornerDownLeft).size(px(11.)).text_color(t.on_primary))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_direction(window, cx))),
                )
                .child(
                    base("composer-question-cancel".into())
                        .border_1()
                        .border_color(t.border_strong)
                        .text_color(t.text)
                        .hover(move |style| style.bg(hover))
                        .child("Cancel")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_direction(window, cx))),
                )
        });
        let dock = v_flex()
            .id("composer-approval")
            .relative()
            .w_full()
            .gap(px(10.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(12.))
            .bg(t.warning.opacity(0.08))
            .border_1()
            .border_color(t.warning.opacity(0.333))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(div().pt(px(1.)).child(Icon::new(IconName::MessageCircle).size(px(14.)).text_color(t.warning)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .when_some(approval.agent.clone(), |column, agent| {
                                column.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(agent))
                            })
                            .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(approval.title.clone()))
                            .when_some(approval.detail.clone(), |column, detail| {
                                column.child(
                                    div()
                                        .id("composer-approval-detail")
                                        .max_h(px(96.))
                                        .overflow_y_scroll()
                                        .text_size(px(12.))
                                        .text_color(t.text_secondary)
                                        .child(detail),
                                )
                            }),
                    ),
            )
            .child(h_flex().w_full().flex_wrap().gap(px(8.)).pl(px(24.)).children(buttons))
            .children(field.map(|field| div().w_full().pl(px(24.)).child(field)));
        rise_in(dock, ElementId::Name(SharedString::from(approval.id.clone())), cx)
    }

    /// A guard's pause: what it saw, who it held, and Continue / Change
    /// approach / Stop. Change approach opens a field for the new direction
    /// (Enter sends it, Esc closes it). Every button is a tab stop.
    fn render_guard_pause(&self, approval: &ApprovalView, guard: SharedString, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let option = |id: &str| approval.options.iter().position(|option| option.id.as_ref() == id);
        let (go_on, change, stop) = (option(GUARD_CONTINUE), option(GUARD_CHANGE), option(GUARD_STOP));
        let changing = self.direction.as_ref().map(|(field, _)| field.clone());
        let countdown = approval
            .expires_at
            .filter(|_| changing.is_none())
            .map(|expires_at| SharedString::from(super::super::guard_countdown(expires_at, super::super::now_ms())));
        let hover = t.hover_bg;
        let accent = t.accent;
        let button = |id: &'static str, label: &'static str, primary: bool| {
            let base = div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(8.))
                .text_size(px(12.))
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(move |style| style.border_color(accent))
                .child(super::super::guards::probe(id));
            if primary {
                base.bg(t.primary)
                    .border_1()
                    .border_color(t.primary)
                    .text_color(t.on_primary)
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(|style| style.opacity(0.9))
                    .child(label)
                    .child(Icon::new(IconName::CornerDownLeft).size(px(11.)).text_color(t.on_primary))
            } else {
                base.border_1().border_color(t.border_strong).text_color(t.text).hover(move |style| style.bg(hover)).child(label)
            }
        };
        let mut buttons = Vec::new();
        if let Some(ix) = go_on {
            buttons.push(
                button("composer-guard-continue", "Continue", changing.is_none())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(Some(ix), cx)))
                    .into_any_element(),
            );
        }
        if change.is_some() && changing.is_none() {
            buttons.push(
                button("composer-guard-change", "Change approach", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_direction(window, cx)))
                    .into_any_element(),
            );
        }
        if let Some(ix) = stop {
            // The plain button's hover fills it; Stop's only reddens.
            let danger = t.danger;
            buttons.push(
                div()
                    .id("composer-guard-stop")
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border_strong)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |style| style.border_color(accent))
                    .hover(move |style| style.text_color(danger))
                    .child("Stop")
                    .child(super::super::guards::probe("composer-guard-stop"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(Some(ix), cx)))
                    .into_any_element(),
            );
        }
        let field = changing.map(|field| {
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(t.panel_bg)
                        .border_1()
                        .border_color(t.accent_border)
                        .child(Input::new(&field).appearance(false).px_0().py_0().text_size(px(12.5))),
                )
                .child(
                    button("composer-guard-send", "Send", true)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_direction(window, cx))),
                )
                .child(
                    button("composer-guard-cancel", "Cancel", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_direction(window, cx))),
                )
        });
        let dock = v_flex()
            .id("composer-approval")
            .relative()
            .w_full()
            .gap(px(10.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(12.))
            .bg(t.warning.opacity(0.08))
            .border_1()
            .border_color(t.warning.opacity(0.333))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(10.))
                    .child(div().pt(px(1.)).child(Icon::new(IconName::ShieldQuestionMark).size(px(14.)).text_color(t.warning)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .gap(px(6.))
                                    .text_size(px(12.))
                                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_color(t.warning).child(guard))
                                    .when_some(approval.agent.clone(), |row, agent| {
                                        row.child(div().flex_none().text_color(t.text_muted).child(format!("paused {agent}")))
                                    }),
                            )
                            // The runtime's title repeats the heading ("Guard · …"): its detail says the rest.
                            .when(!approval.title.starts_with("Guard"), |column| {
                                column.child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text).child(approval.title.clone()))
                            })
                            .when_some(approval.detail.clone(), |column, detail| {
                                column.child(
                                    div()
                                        .id("composer-approval-detail")
                                        .max_h(px(96.))
                                        .overflow_y_scroll()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(12.))
                                        .text_color(t.text_secondary)
                                        .child(detail),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .when_some(countdown, |row, countdown| {
                                row.child(
                                    div()
                                        .id("composer-guard-countdown")
                                        .flex_none()
                                        .text_size(px(11.5))
                                        .text_color(t.text_muted)
                                        .child(countdown)
                                        .managed_tooltip(|window, cx| {
                                            Tooltip::new("Unanswered, it goes on as if you clicked Continue. Change approach stops the countdown.")
                                                .build(window, cx)
                                        }),
                                )
                            })
                            .children(buttons),
                    ),
            )
            .children(field.map(|field| div().w_full().pl(px(24.)).child(field)));
        rise_in(dock, ElementId::Name(SharedString::from(approval.id.clone())), cx)
    }

    /// The input card: chips (or the live dictation row), the prompt and
    /// the bar.
    fn render_card(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let top = match &self.dictation {
            Some(_) => Some(self.render_live(t, cx)),
            None => self.render_chips(t, cx),
        };
        let prompt = if self.dictation.is_some() {
            self.render_dictated(t, cx)
        } else {
            // The editor's own 4px inset lines the text up with the card's padding.
            div()
                .mx(px(-4.))
                .child(
                    Textarea::new(&self.input)
                        .appearance(false)
                        .xsmall()
                        .text_size(px(13.5)),
                )
                .into_any_element()
        };
        let bar = self.render_bar(t, window, cx);
        let accent = t.accent;
        // No drop target of its own: the chat panel around it takes drops
        // anywhere and shows the one highlight.
        v_flex()
            .id("composer-card")
            .w_full()
            .gap(px(10.))
            .pt(px(11.))
            .pr(px(12.))
            .pb(px(10.))
            .pl(px(14.))
            .rounded(px(14.))
            .map(|card| {
                if self.dictation.is_some() {
                    card.border(px(1.5))
                        .border_color(accent.opacity(0.5))
                        .bg(t.panel_bg)
                        .shadow(vec![BoxShadow {
                            color: accent.opacity(0.19),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(18.),
                            spread_radius: px(0.),
                            inset: false,
                        }])
                } else {
                    card.border_1().border_color(t.border_strong).bg(t.pill_bg.opacity(0.8))
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.dictation.is_none() {
                        this.input.focus_handle(cx).focus(window, cx);
                    }
                }),
            )
            .children(top)
            .child(prompt)
            .child(bar)
            .into_any_element()
    }

    /// A steer box: chips (or the live dictation row) over one row of the
    /// prompt, the paperclip, the mic and send.
    fn render_steer(&mut self, look: SteerBox, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let k = look.scale;
        let dictating = self.dictation.as_ref();
        let top = match dictating {
            Some(_) => Some(self.render_live(t, cx)),
            None => self.render_chips(t, cx),
        };
        let prompt = if dictating.is_some() {
            self.render_dictated(t, cx)
        } else {
            // The editor's own 4px inset lines the text up with the padding.
            div()
                .w_full()
                .mx(px(-4.))
                .child(Textarea::new(&self.input).appearance(false).xsmall().text_size(px(13. * k)))
                .into_any_element()
        };
        let button = |id: &'static str| {
            div()
                .id(id)
                .size(px(26. * k))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8. * k))
        };
        let quiet = t.pill_bg.opacity(0.8);
        let hover = t.hover_bg;
        let paperclip = dictating.is_none().then(|| {
            button("composer-attach")
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(IconName::Paperclip).size(px(14. * k)).text_color(t.text_secondary))
                .managed_tooltip(|window, cx| Tooltip::new("Attach files").build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)))
        });
        let danger = t.danger;
        let listening = dictating.is_some();
        let mic = button("composer-mic").cursor_pointer();
        let mic = if listening {
            mic.bg(danger.opacity(0.15))
                .border_1()
                .border_color(danger.opacity(0.5))
                .hover(move |this| this.bg(danger.opacity(0.22)))
                .child(Icon::new(IconName::Mic).size(px(14. * k)).text_color(danger))
        } else {
            mic.hover(move |this| this.bg(hover))
                .child(Icon::new(IconName::Mic).size(px(14. * k)).text_color(t.text_secondary))
        }
        .managed_tooltip(move |window, cx| {
            Tooltip::new(if listening { "Stop dictating" } else { "Dictate · or hold" })
                .key_binding((!listening).then(|| Keystroke::parse("ctrl-space").ok().map(Kbd::new)).flatten())
                .build(window, cx)
        })
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_dictation(window, cx)));
        let can_send = self.can_send && (listening || self.has_content());
        let steers = self.send_kind() == keys::SendKind::Steer;
        let enter = self.key_hints.keys.send.as_ref().map(|key| key.keystroke.clone());
        let send = button("composer-send")
            .bg(t.primary)
            .child(Icon::new(IconName::ArrowUp).size(px(14. * k)).text_color(t.on_primary))
            .when(!self.can_send, |send| send.opacity(0.45))
            .when(can_send, |send| {
                send.cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.dictation.is_some() {
                            this.finish_dictation(true, cx);
                        } else {
                            this.submit(this.busy, window, cx);
                        }
                    }))
            })
            .managed_tooltip(move |window, cx| {
                Tooltip::new(if steers { "Steer" } else { "Send" }).key_binding(enter.clone().map(Kbd::new)).build(window, cx)
            });
        let row = h_flex()
            .w_full()
            .items_end()
            .gap(px(6. * k))
            .children(look.icon.map(|(icon, color)| {
                div()
                    .flex_none()
                    .h(px(26. * k))
                    .flex()
                    .items_center()
                    .pr(px(2. * k))
                    .child(Icon::new(icon).size(px(14. * k)).text_color(color(t)))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(26. * k))
                    .flex()
                    .items_center()
                    .child(prompt),
            )
            .children(paperclip)
            .child(mic)
            .child(send);
        let (accent, accent_border, accent_tint) = (t.accent, t.accent_border, t.accent_tint);
        v_flex()
            .id("composer-card")
            .w_full()
            .gap(px(8. * k))
            .when(look.framed, |card| {
                card.py(px(6. * k))
                    .pl(px(12. * k))
                    .pr(px(6. * k))
                    .rounded(px(12. * k))
                    .map(|card| {
                        if listening {
                            card.border(px(1.5)).border_color(accent.opacity(0.5)).bg(t.panel_bg).shadow(vec![BoxShadow {
                                color: accent.opacity(0.19),
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(18.),
                                spread_radius: px(0.),
                                inset: false,
                            }])
                        } else {
                            card.border_1().border_color(t.border_strong).bg(quiet)
                        }
                    })
                    .when(top.is_some(), |card| card.pt(px(9. * k)))
            })
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent_border).bg(accent_tint))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.add_paths(paths.paths().to_vec(), cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.dictation.is_none() {
                        this.input.focus_handle(cx).focus(window, cx);
                    }
                }),
            )
            .children(top)
            .child(row)
            .into_any_element()
    }

    /// The `@name` offers while an `@` is typed first, and the slash
    /// commands while a `/` is.
    fn render_mentions(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.slash_matches.is_empty() {
            return Some(self.render_slash(t, cx));
        }
        if self.mention_matches.is_empty() {
            return None;
        }
        let hover = t.hover_bg;
        let pills = self.mention_matches.iter().enumerate().map(|(ix, name)| {
            let picked = name.clone();
            div()
                .id(("composer-mention", ix))
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.raised_bg)
                .font_family(t.mono_font.clone())
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(SharedString::from(format!("@{name}")))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.complete_mention(picked.clone(), window, cx)
                }))
        });
        Some(h_flex().w_full().gap(px(6.)).flex_wrap().children(pills).into_any_element())
    }

    /// A pill per slash command `/` starts: `/resume  Resume an earlier chat`.
    fn render_slash(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.hover_bg;
        let pills = self.slash_matches.iter().enumerate().map(|(ix, (name, about))| {
            let picked: &'static str = name;
            h_flex()
                .id(("composer-slash", ix))
                .flex_none()
                .gap(px(8.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(20.))
                .bg(t.raised_bg)
                .text_size(px(11.5))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_color(t.text_secondary)
                        .child(SharedString::from(format!("/{name}"))),
                )
                .child(div().text_color(t.text_muted).child(*about))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.complete_slash(picked, window, cx)))
        });
        h_flex().w_full().gap(px(6.)).flex_wrap().children(pills).into_any_element()
    }

    /// Pinned file and selection chips, then attachments, then "+".
    fn render_chips(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.chips.is_empty() {
            return None;
        }
        let chips: Vec<AnyElement> = self
            .chips
            .iter()
            .enumerate()
            .map(|(ix, chip)| self.render_chip(ix, chip, t, cx))
            .collect();
        let hover = t.pill_bg;
        let add = div()
            .id("composer-chip-add")
            .w(px(22.))
            .h(px(20.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(IconName::Plus).size(px(12.)).text_color(t.text_muted))
            .managed_tooltip(|window, cx| Tooltip::new("Attach files").build(window, cx))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)));
        Some(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .children(chips)
                .child(add)
                .into_any_element(),
        )
    }

    fn render_chip(&self, ix: usize, chip: &Chip, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let source = chip.source;
        let tooltip = chip.tooltip.clone();
        let remove_bg = t.hover_bg;
        let remove = div()
            .id(("composer-chip-remove", ix))
            .absolute()
            .top(px(-5.))
            .right(px(-5.))
            .size(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(remove_bg)
            .border_1()
            .border_color(t.border_strong)
            .opacity(0.)
            .group_hover(chip.group.clone(), |this| this.opacity(1.))
            .cursor_pointer()
            .child(Icon::new(IconName::X).size(px(9.)).text_color(t.text_secondary))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.remove_chip(source, cx)
            }));
        let glyph = match &chip.image {
            Some(path) => img(path.clone())
                .flex_none()
                .size(px(18.))
                .rounded(px(4.))
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => file_icon(&chip.path, t.text_muted, t).size(px(12.)).into_any_element(),
        };
        h_flex()
            .id(("composer-chip", ix))
            .group(chip.group.clone())
            .relative()
            .flex_none()
            .gap(px(if chip.image.is_some() { 6. } else { 5. }))
            .py(px(2.))
            .pl(px(if chip.image.is_some() { 2. } else { 5. }))
            .pr(px(7.))
            .rounded(px(6.))
            .bg(t.pill_bg)
            .child(glyph)
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .child(chip.name.clone()),
            )
            .when_some(chip.lines.clone(), |this, lines| {
                this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(lines))
            })
            .child(remove)
            .managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .into_any_element()
    }

    /// The live row while dictating: the recording dot, "Listening", the
    /// clock, the waveform and where the speech goes (or the download).
    fn render_live(&self, t: &Tokens, cx: &App) -> AnyElement {
        let Some(dictation) = &self.dictation else {
            return div().into_any_element();
        };
        let danger = t.danger;
        let dot = div()
            .flex_none()
            .size(px(9.))
            .rounded_full()
            .bg(danger)
            .shadow(vec![BoxShadow {
                color: danger.opacity(0.667),
                offset: point(px(0.), px(0.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            }]);
        let pulse = motion::duration(PULSE, cx);
        let dot = if pulse.is_zero() || dictation.finishing {
            dot.into_any_element()
        } else {
            dot.with_animation("composer-rec", Animation::new(pulse).repeat(), |dot, t| {
                dot.opacity(0.55 + 0.45 * (t * PI).cos().abs())
            })
            .into_any_element()
        };
        let bars = dictation.wave.bars().map(|level| {
            div()
                .flex_none()
                .w(px(3.))
                .h(px(voice::bar_height(level)))
                .rounded(px(1.5))
                .bg(if level >= voice::SPEAKING { t.accent } else { t.line_number })
        });
        let right: SharedString = match dictation.download {
            Some((done, total)) => voice::download_label(done, total),
            None => SharedString::new_static("local Whisper · offline"),
        };
        h_flex()
            .w_full()
            .gap(px(10.))
            .child(dot)
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text)
                    .child(if dictation.finishing { "Transcribing" } else { "Listening" }),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(voice::clock(dictation.started.elapsed())),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .gap(px(3.))
                    .overflow_hidden()
                    .children(bars),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(t.line_number)
                    .child(right),
            )
            .into_any_element()
    }

    /// What's typed, then the partial transcript in muted ink, then the caret.
    fn render_dictated(&self, t: &Tokens, cx: &App) -> AnyElement {
        let typed = self.input.read(cx).value();
        let partial = self.dictation.as_ref().map_or("", |dictation| dictation.partial.trim());
        let joined = voice::join(&typed, partial);
        let muted_from = typed.len().min(joined.len());
        let text = StyledText::new(SharedString::from(joined.clone())).with_highlights([(
            muted_from..joined.len(),
            HighlightStyle { color: Some(t.text_muted), ..HighlightStyle::default() },
        )]);
        h_flex()
            .w_full()
            .items_end()
            .min_h(px(20.))
            .text_size(px(13.5))
            .text_color(t.text)
            .child(div().min_w_0().child(text))
            .child(div().flex_none().mb(px(2.)).w(px(1.5)).h(px(17.)).bg(t.accent))
            .into_any_element()
    }

    /// Mode, model pill (or compacting), the compact offer, the key hint,
    /// paperclip, mic and send; while a turn runs Stop, and beside it send
    /// as Queue once there is something to send.
    fn render_bar(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let modes = self.modes_available.then(|| self.render_modes(t, window, cx));
        let pill = match self.compacting {
            Some(since) => Some(self.render_compacting(since, t, cx)),
            None => self.render_model(t, window, cx),
        };
        let offer = self.render_compact_offer(t, cx);
        let flow = self.render_flow(t, cx);
        let dictating = self.dictation.as_ref();
        let compacting = self.compacting.is_some();
        let said: Option<SharedString> = match dictating {
            Some(dictation) if dictation.finishing => Some("Transcribing…".into()),
            Some(dictation) if dictation.push_to_talk => Some("Release Ctrl+Space to stop · Esc cancels".into()),
            Some(_) => Some("Enter or the mic stops · Esc cancels".into()),
            None if compacting => Some("You can keep typing; it sends when compaction ends".into()),
            // What the keys do, below.
            None if self.busy => None,
            None => Some(self.key_hints.idle.clone()),
        };
        // The hint has what the bar has left, and keeps to its right.
        let hint = match said {
            Some(said) => h_flex().flex_1().min_w_0().justify_end().child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(t.line_number)
                    .child(said),
            ),
            // "Enter queues" and "Ctrl+Enter steers", the keys a shade
            // brighter: side by side, or one over the other where the bar
            // has no room for both in a line.
            None => {
                let key = HighlightStyle { color: Some(t.text_muted), ..HighlightStyle::default() };
                div()
                    .flex_1()
                    .min_w_0()
                    .max_h(px(28.))
                    .overflow_hidden()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_x(px(10.))
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .text_color(t.line_number)
                    .children(self.key_hints.busy.iter().map(|(does, key_len)| {
                        div()
                            .max_w_full()
                            .truncate()
                            .child(StyledText::new(does.clone()).with_highlights([(0..*key_len, key)]))
                    }))
            }
        };
        let quiet = t.pill_bg.opacity(0.8);
        let hover = t.hover_bg;
        // The first thing to go where Stop and send have no room together.
        let paperclip = (!compacting && dictating.is_none() && self.fold() < BarFold::Bare).then(|| {
            square("composer-attach")
                .bg(quiet)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(Icon::new(IconName::Paperclip).size(px(14.)).text_color(t.text_secondary))
                .managed_tooltip(|window, cx| Tooltip::new("Attach files").build(window, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_files(cx)))
        });
        let danger = t.danger;
        let mic = (!compacting).then(|| {
            let mic = square("composer-mic").cursor_pointer();
            let mic = if dictating.is_some() {
                mic.bg(danger.opacity(0.15))
                    .border_1()
                    .border_color(danger.opacity(0.5))
                    .hover(move |this| this.bg(danger.opacity(0.22)))
                    .child(Icon::new(IconName::Mic).size(px(14.)).text_color(danger))
            } else {
                mic.bg(quiet)
                    .hover(move |this| this.bg(hover))
                    .child(Icon::new(IconName::Mic).size(px(14.)).text_color(t.text_secondary))
            };
            let listening = dictating.is_some();
            mic.managed_tooltip(move |window, cx| {
                Tooltip::new(if listening { "Stop dictating" } else { "Dictate · or hold" })
                    .key_binding((!listening).then(|| Keystroke::parse("ctrl-space").ok().map(Kbd::new)).flatten())
                    .build(window, cx)
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_dictation(window, cx)))
        });
        let working = self.working();
        let can_send = dictating.is_some() || self.has_content();
        // While a turn runs Stop is the bar's action; once there is
        // something to send it steps back for the send button beside it.
        let stop = working.then(|| {
            let stop = square("composer-stop").cursor_pointer();
            let stop = if can_send {
                stop.bg(quiet)
                    .hover(move |this| this.bg(hover))
                    .child(Icon::new(IconName::Square).size(px(13.)).text_color(t.text_secondary))
            } else {
                stop.bg(t.primary)
                    .hover(|this| this.opacity(0.9))
                    .child(Icon::new(IconName::Square).size(px(14.)).text_color(t.on_primary))
            };
            stop.managed_tooltip(|window, cx| Tooltip::new("Stop").build(window, cx))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ComposerEvent::Stop)))
        });
        // The send button is what Enter does: send, or queue behind a turn.
        let queues = self.send_kind() == keys::SendKind::Queue;
        let tip: SharedString = match (queues, compacting) {
            (false, _) => "Send".into(),
            (true, false) => self.key_hints.queue_tip.clone(),
            (true, true) => keys::queue_tooltip(&self.key_hints.keys, true),
        };
        let enter = self.key_hints.keys.send.as_ref().map(|key| key.keystroke.clone());
        let icon = if queues { IconName::ListPlus } else { IconName::ArrowUp };
        let send = square("composer-send");
        let send = if working && !can_send {
            // Beside Stop with nothing to queue yet, it waits quietly.
            send.bg(quiet).child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
        } else {
            // Drawn full strength even when empty, as the frames do; it
            // only takes a press once there is something to send.
            send.bg(t.primary).child(Icon::new(icon).size(px(14.)).text_color(t.on_primary))
        };
        let send = send
            .when(can_send, |send| {
                send.cursor_pointer()
                    .hover(|this| this.opacity(0.9))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.dictation.is_some() {
                            this.finish_dictation(true, cx);
                        } else {
                            this.submit(false, window, cx);
                        }
                    }))
            })
            .managed_tooltip(move |window, cx| {
                Tooltip::new(tip.clone()).key_binding(enter.clone().map(Kbd::new)).build(window, cx)
            });
        let width = self.bar_width.clone();
        let load = self.load();
        h_flex()
            .relative()
            .w_full()
            .gap(px(8.))
            // Measures the bar; crossing a fold width redraws once.
            .child(
                canvas(
                    move |bounds, window, _| {
                        let before = bar_fold(width.get(), load);
                        width.set(bounds.size.width);
                        if bar_fold(bounds.size.width, load) != before {
                            window.refresh();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            // What can be cut is cut here, in a bar too narrow for all of
            // it: the mic, Stop and send keep their place at its end.
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(8.))
                    .children(modes)
                    .children(pill)
                    .children(flow)
                    .children(offer)
                    .child(hint),
            )
            .children(paperclip)
            .children(mic)
            .child(h_flex().flex_none().gap(px(PAIR_GAP)).children(stop).child(send))
            .into_any_element()
    }

    /// Ask / Edit / Auto; in a narrow bar only the active one, which
    /// switches to the next on click.
    fn render_modes(&self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let key = cx.entity_id().as_u64() * MODES.len() as u64;
        let folded = self.fold() >= BarFold::Modes;
        let active = MODES.iter().position(|(mode, _, _)| self.mode == *mode).unwrap_or(0);
        let segments = MODES.iter().enumerate().filter(|(ix, _)| !folded || *ix == active).map(|(ix, (mode, label, tip))| {
            let selected = self.mode == *mode;
            let on = ease(
                ease_id("composer-mode", key + ix as u64),
                if selected { 1. } else { 0. },
                SELECT_EASE,
                window,
                cx,
            );
            let mode = *mode;
            let next = MODES[(ix + 1) % MODES.len()].0;
            let tip = *tip;
            let hover = t.text_secondary;
            div()
                .id(("composer-mode", ix))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .bg(t.hover_bg.opacity(on))
                .text_color(mix(t.text_muted, t.text, on))
                .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .when(!selected || folded, |this| this.cursor_pointer().hover(move |this| this.text_color(hover)))
                .child(*label)
                .managed_tooltip(move |window, cx| {
                    let tip: SharedString = if folded { format!("{tip} · click for the next mode").into() } else { tip.into() };
                    Tooltip::new(tip).build(window, cx)
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_mode_from_user(if folded { next } else { mode }, cx)
                }))
        });
        h_flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .border_1()
            .border_color(t.border)
            .children(segments)
            .into_any_element()
    }

    /// The model pill: the context ring around the provider's logo, the
    /// model and its effort.
    fn render_model(&self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ModelPill { label, effort, logo } = self.model.clone()?;
        // The effort is the first thing a narrow bar drops.
        let effort = effort.filter(|_| self.fold() == BarFold::None);
        let used = self.context.map_or(0., |context| context.used.clamp(0., 1.));
        let shown = ease(ease_id("composer-ring", cx.entity_id().as_u64()), used, SELECT_EASE, window, cx);
        let color = ring::fill_color(ring::fill(used), t);
        let bounds = self.model_bounds.clone();
        let hover = t.pill_bg;
        Some(
            h_flex()
                .id("composer-model")
                .relative()
                // Shrinks (the model name ellipsizes) before anything clips.
                .flex_shrink(1.)
                .min_w(px(48.))
                .overflow_hidden()
                // The 16px ring takes 1px from each of the padding, the gap
                // and the vertical padding, so the pill keeps the height and
                // the name the place they had beside a 14px ring.
                .gap(px(6.))
                .py(px(2.))
                .pl(px(5.))
                .pr(px(8.))
                .rounded(px(8.))
                .cursor_pointer()
                .when(self.tip.shown, |this| this.bg(hover))
                .hover(move |this| this.bg(hover))
                .child(ring::ring(ring::SMALL, shown, color, t, None, logo))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(label),
                )
                .when_some(effort, |this, effort| {
                    this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(effort))
                })
                .child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(t.text_muted))
                .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.hover_tip(Some(*hovered), None, cx)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_model_picker(cx)))
                .into_any_element(),
        )
    }

    /// The Flock flow chip: the flow's name, "· this chat" when the chat
    /// picked it; its menu (titled "Flock flow", not to be confused with
    /// the Flow board) switches the chat's flow from the next prompt.
    fn render_flow(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.steer_box.is_some() || self.compacting.is_some() || self.dictation.is_some() || self.fold() >= BarFold::Flow {
            return None;
        }
        let FlowPill { name, this_chat, current, flows } = self.flow.clone()?;
        let fold = self.fold();
        let label = this_chat && shows_this_chat(fold);
        let busy = self.busy;
        let hover = t.pill_bg;
        let weak = cx.weak_entity();
        let edit = (&*current != dove_flow::BUILTIN_ID).then(|| current.clone());
        let chip =
            Button::new("composer-flow")
                .ghost()
                .tab_stop(false)
                .flex_shrink(1.)
                .min_w(px(40.))
                .overflow_hidden()
                .py(px(2.))
                .pl(px(7.))
                .pr(px(8.))
                .h(px(22.))
                .rounded(px(8.))
                .hover(move |this| this.bg(hover))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap(px(5.))
                        .child(Icon::new(IconName::Workflow).size(px(12.)).text_color(t.text_muted).flex_none())
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(name))
                        .when(label, |this| {
                            this.child(div().flex_none().text_size(px(THIS_CHAT_SIZE)).text_color(t.text_muted).child(THIS_CHAT))
                        })
                        .child(Icon::new(IconName::ChevronDown).size(px(11.)).text_color(t.text_muted).flex_none()),
                )
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu: PopupMenu, _, _| {
                    menu = menu.min_w(px(240.)).max_h(px(360.)).scrollable(true).label("Flock flow for this chat");
                    if busy {
                        menu = menu.label("Switch Flock flows after this turn");
                    }
                    for (id, name, refused) in &flows {
                        let (weak, id) = (weak.clone(), id.clone());
                        let label: SharedString = match refused {
                            Some(why) => format!("{name} · {why}").into(),
                            None => name.clone(),
                        };
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(id == current)
                                .disabled(busy || refused.is_some())
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |_, cx| cx.emit(ComposerEvent::FlowPicked(id.clone())));
                                }),
                        );
                    }
                    if let Some(id) = edit.clone() {
                        let weak = weak.clone();
                        menu = menu.separator().item(PopupMenuItem::new("Edit Flock flow…").on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |_, cx| cx.emit(ComposerEvent::EditFlow(id.clone())));
                        }));
                    }
                    menu
                });
        // Measures the chip, which keeps its width whatever the bar's (the
        // menu wraps it): the fold counts it in while a turn runs, with
        // "· this chat" whether that shows or not, so that the fold does
        // not change what it is charged.
        let (bar, flow, load) = (self.bar_width.clone(), self.flow_width.clone(), self.load());
        let ui_font = t.ui_font.clone();
        let measure = canvas(
            move |bounds, window, _| {
                let before = bar_fold(bar.get(), BarLoad { flow: flow.get(), ..load });
                let label = || this_chat_width(&ui_font, window);
                flow.set(flow_charge(bounds.size.width + px(GAP), label, this_chat, fold));
                if bar_fold(bar.get(), BarLoad { flow: flow.get(), ..load }) != before {
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        );
        Some(div().relative().flex_none().child(chip).child(measure.absolute().size_full()).into_any_element())
    }

    /// The pill while compacting: a spinning ring and "compacting…".
    fn render_compacting(&self, since: std::time::Instant, t: &Tokens, cx: &App) -> AnyElement {
        let logo = self.model.as_ref().and_then(|model| model.logo);
        // Without motion the ring holds still on a short arc.
        let spin = (!motion::duration(SELECT_EASE, cx).is_zero()).then_some(since);
        h_flex()
            .flex_none()
            .gap(px(6.))
            .py(px(2.))
            .pl(px(5.))
            .pr(px(8.))
            .rounded(px(8.))
            .bg(t.accent.opacity(0.10))
            .child(ring::ring(ring::SMALL, 0.3, t.accent, t, spin, logo))
            .child(div().text_size(px(11.5)).text_color(t.accent).child("compacting…"))
            .into_any_element()
    }

    /// "91% full · Compact now", from 85% when the agent can compact.
    fn render_compact_offer(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let fold = self.fold();
        if !self.offers_compact() || fold == BarFold::Bare {
            return None;
        }
        let danger = t.git_deleted;
        Some(
            h_flex()
                .id("composer-compact-offer")
                .flex_none()
                .gap(px(6.))
                .px(px(9.))
                .py(px(3.))
                .rounded(px(20.))
                .bg(danger.opacity(0.12))
                .cursor_pointer()
                .hover(move |this| this.bg(danger.opacity(0.18)))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(danger)
                        .child(self.context_labels.full.clone()),
                )
                // A folded bar keeps "91% full"; the click and the tooltip
                // still say what it does.
                .when(fold < BarFold::Modes, |chip| {
                    chip.child(div().text_size(px(11.5)).text_color(t.text_secondary).child("· Compact now"))
                })
                .managed_tooltip(|window, cx| {
                    Tooltip::new("Compact now: summarize older turns")
                        .key_binding(Keystroke::parse(crate::actions::secondary!("shift-k")).ok().map(Kbd::new))
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.compact(cx)))
                .into_any_element(),
        )
    }

    /// The card over the model pill: the ring at 28px, the numbers, what
    /// fills the context, when it compacts, and Compact now.
    fn render_tip(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.tip.shown || self.compacting.is_some() || self.dictation.is_some() || self.model.is_none() {
            return None;
        }
        let context = self.context?;
        let labels = &self.context_labels;
        let color = ring::fill_color(ring::fill(context.used), t);
        let hover = t.hover_bg;
        let rows = labels.rows.iter().map(|(label, value)| {
            h_flex()
                .w_full()
                .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(*label))
                .child(div().flex_1())
                .child(
                    div()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(value.clone()),
                )
        });
        let card = v_flex()
            .id("composer-context-card")
            .w(px(280.))
            .gap(px(8.))
            .py(px(12.))
            .px(px(14.))
            .rounded(px(12.))
            .bg(t.panel_bg)
            .backdrop_blur(t.popover_blur)
            .border_1()
            .border_color(t.border_strong)
            .shadow(vec![BoxShadow {
                color: t.shadow.opacity(0.8),
                offset: point(px(0.), px(10.)),
                blur_radius: px(28.),
                spread_radius: px(0.),
                inset: false,
            }])
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.hover_tip(None, Some(*hovered), cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(ring::ring(ring::LARGE, context.used.clamp(0., 1.), color, t, None, None))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(labels.title.clone()),
                            )
                            .when_some(labels.tokens.clone(), |this, tokens| {
                                this.child(
                                    div()
                                        .font_family(t.mono_font.clone())
                                        .text_size(px(11.5))
                                        .text_color(t.text_muted)
                                        .child(tokens),
                                )
                            }),
                    ),
            )
            .when(!labels.rows.is_empty(), |card| {
                card.child(v_flex().w_full().gap(px(4.)).children(rows))
            })
            .child(div().w_full().h(px(1.)).bg(t.border))
            .child(
                div()
                    .w_full()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text_muted)
                    .child(labels.note.clone()),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("composer-compact-now")
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border_strong)
                            .text_size(px(12.))
                            .text_color(t.text)
                            .cursor_pointer()
                            .hover(move |this| this.bg(hover))
                            .child("Compact now")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.compact(cx))),
                    )
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(px(10.5))
                            .text_color(t.line_number)
                            .child(concat!(crate::actions::secondary_name!(), " Shift K")),
                    ),
            );
        let fade = motion::duration(TIP_FADE, cx);
        let card = if fade.is_zero() {
            card.into_any_element()
        } else {
            card.with_animation("composer-context-card-in", Animation::new(fade), |card, t| card.opacity(t))
                .into_any_element()
        };
        Some(
            deferred(
                anchored()
                    .attach(self.model_bounds.get(), Anchor::TopCenter)
                    .anchor(Anchor::BottomCenter)
                    .offset(point(px(0.), px(-4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(card),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// A turn runs and the bar shows Stop (not while compacting or
    /// dictating, which have the bar to themselves).
    fn working(&self) -> bool {
        self.busy && self.compacting.is_none() && self.dictation.is_none()
    }

    /// The "91% full · Compact now" chip shows.
    fn offers_compact(&self) -> bool {
        self.can_compact() && self.context.is_some_and(|context| ring::fill(context.used) == ring::Fill::Full)
    }

    fn load(&self) -> BarLoad {
        let flow = if self.flow.is_some() { self.flow_width.get() } else { px(0.) };
        BarLoad { working: self.working(), flow, offer: self.offers_compact() }
    }

    fn fold(&self) -> BarFold {
        bar_fold(self.bar_width.get(), self.load())
    }
}

/// What the flow chip adds when the chat picked its flow, at the size
/// it is drawn.
const THIS_CHAT: &str = "· this chat";
const THIS_CHAT_SIZE: f32 = 11.5;
/// The gap before it in the chip.
const THIS_CHAT_GAP: f32 = 5.;

/// Whether the flow chip shows [`THIS_CHAT`] (when the chat picked its
/// flow) at `fold`.
fn shows_this_chat(fold: BarFold) -> bool {
    fold == BarFold::None
}

/// [`THIS_CHAT`]'s width with its gap, as the chip lays it out.
fn this_chat_width(ui_font: &SharedString, window: &mut Window) -> Pixels {
    let run = TextRun {
        len: THIS_CHAT.len(),
        font: font(ui_font.clone()),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(SharedString::new_static(THIS_CHAT), px(THIS_CHAT_SIZE), &[run], None);
    px(f32::from(line.width()).ceil() + THIS_CHAT_GAP)
}

/// What the bar is charged for a flow chip measured `drawn` wide (with
/// its gap) at `fold`: with [`THIS_CHAT`] (`label` wide, with its gap)
/// when the chat picked its flow, whether the chip shows it or not. Were
/// it charged only what is drawn, a bar whose fold drops the label would
/// measure a narrower chip, unfold, show the label, and fold again, every
/// frame.
fn flow_charge(drawn: Pixels, label: impl FnOnce() -> Pixels, this_chat: bool, fold: BarFold) -> Pixels {
    if this_chat && !shows_this_chat(fold) { drawn + label() } else { drawn }
}

/// How much the composer's bottom bar has folded to fit its width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BarFold {
    None,
    /// The model pill's effort label is gone.
    Effort,
    /// The mode segments show only the active one, and the compact offer
    /// only how full the context is.
    Modes,
    /// The flow chip is gone (while a turn runs it switches nothing).
    Flow,
    /// The active mode, the ring, the mic, Stop and send are what is left:
    /// the paperclip (files still drop and paste in) and the compact offer
    /// are gone, too.
    Bare,
}

/// What the bar carries beyond its idle set (modes, ring, model, effort,
/// hint, attach, mic, send).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BarLoad {
    /// A turn runs: Stop sits beside send, and the hint is not to be cut.
    working: bool,
    /// The Flock flow chip's width with its gap; zero without the chip.
    flow: Pixels,
    /// The "91% full · Compact now" chip shows.
    offer: bool,
}

/// The bar's gap, which each chip adds to its own width.
const GAP: f32 = 8.;
/// The gap between Stop and the send button beside it.
const PAIR_GAP: f32 = 4.;
/// What the bar carries more while a turn runs: Stop beside send, and a
/// hint that is not to be cut (the idle one may be), whose longer line,
/// "Ctrl+Enter steers", is some 60px more than a folding bar leaves it.
const WORKING_EXTRA: f32 = 28. + PAIR_GAP + 58.;
/// The narrowest bar that holds, while a turn runs, the folded mode, the
/// ring with the model's name cut short, the whole hint, the paperclip,
/// the mic, Stop and send.
const WORKING_FOLDED: f32 = 350.;
/// The narrowest bar that holds the folded mode, the ring, the paperclip,
/// the mic, Stop and send, with no room for the hint.
const WORKING_MIN: f32 = 246.;
/// The compact offer with its gap, whole ("91% full · Compact now") and as
/// a folded bar shows it ("91% full").
const OFFER: f32 = 154. + GAP;
const OFFER_SHORT: f32 = 64. + GAP;

/// The fold for a bar `width` wide. The idle bar (modes, ring, model,
/// effort, hint, attach, mic, send) needs about 430px, and lets the chips
/// that show cut its hint. While a turn runs the bar needs
/// [`WORKING_EXTRA`] more and the chips' widths on top, since the hint is
/// to stay whole: folded, it keeps the flow chip only where there is room
/// for it beside the hint, and where Stop and send would not fit beside
/// the rest it goes bare.
fn bar_fold(width: Pixels, load: BarLoad) -> BarFold {
    let (mut width, mut folded) = (width, px(0.));
    if load.working {
        let offer = |width: f32| if load.offer { px(width) } else { px(0.) };
        if width < px(WORKING_MIN) + offer(OFFER_SHORT) {
            return BarFold::Bare;
        }
        if width < px(WORKING_FOLDED) + load.flow + offer(OFFER_SHORT) {
            return BarFold::Flow;
        }
        folded = load.flow + offer(OFFER);
        width -= px(WORKING_EXTRA);
    }
    if width - folded >= px(430.) {
        BarFold::None
    } else if width - folded >= px(370.) {
        BarFold::Effort
    } else {
        BarFold::Modes
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::px;

    use super::{BarFold, BarLoad, bar_fold, flow_charge, shows_this_chat};

    const IDLE: BarLoad = BarLoad { working: false, flow: px(0.), offer: false };
    const WORKING: BarLoad = BarLoad { working: true, flow: px(0.), offer: false };

    #[test]
    fn the_bar_folds_sooner_while_a_turn_runs() {
        assert_eq!(bar_fold(px(430.), IDLE), BarFold::None);
        assert_eq!(bar_fold(px(429.), IDLE), BarFold::Effort);
        assert_eq!(bar_fold(px(369.), IDLE), BarFold::Modes);
        assert_eq!(bar_fold(px(200.), IDLE), BarFold::Modes);
        // A turn runs: Stop and the whole hint take 90px of the same bar.
        assert_eq!(bar_fold(px(520.), WORKING), BarFold::None);
        assert_eq!(bar_fold(px(519.), WORKING), BarFold::Effort);
        assert_eq!(bar_fold(px(460.), WORKING), BarFold::Effort);
        assert_eq!(bar_fold(px(459.), WORKING), BarFold::Modes);
        assert_eq!(bar_fold(px(350.), WORKING), BarFold::Modes);
        // Narrower, the hint is what gives (there is no chip to take away),
        // and in the narrowest blocks the paperclip goes, so that Stop and
        // send stay.
        assert_eq!(bar_fold(px(349.), WORKING), BarFold::Flow);
        assert_eq!(bar_fold(px(246.), WORKING), BarFold::Flow);
        assert_eq!(bar_fold(px(245.), WORKING), BarFold::Bare);
    }

    #[test]
    fn the_chips_that_show_while_a_turn_runs_are_part_of_what_the_bar_needs() {
        // "Flock (default)" with its gap, as measured.
        let flow = BarLoad { flow: px(127.), ..WORKING };
        let offer = BarLoad { offer: true, ..WORKING };
        let both = BarLoad { flow: px(127.), offer: true, ..WORKING };
        // Each chip moves the folds by its width.
        assert_eq!(bar_fold(px(647.), flow), BarFold::None);
        assert_eq!(bar_fold(px(646.), flow), BarFold::Effort);
        assert_eq!(bar_fold(px(586.), flow), BarFold::Modes);
        assert_eq!(bar_fold(px(682.), offer), BarFold::None);
        assert_eq!(bar_fold(px(621.), offer), BarFold::Modes);
        assert_eq!(bar_fold(px(809.), both), BarFold::None);
        // The agent block of a 1200px window has a 451px bar. Folded, it
        // holds the short offer beside the whole hint, but not the flow
        // chip: that goes, the hint stays.
        assert_eq!(bar_fold(px(451.), offer), BarFold::Modes);
        assert_eq!(bar_fold(px(451.), flow), BarFold::Flow);
        assert_eq!(bar_fold(px(477.), flow), BarFold::Modes);
        assert_eq!(bar_fold(px(451.), both), BarFold::Flow);
        // A 960px window's block has a 211px bar: Stop and send would not
        // fit beside a chip, so both chips go with the paperclip.
        assert_eq!(bar_fold(px(211.), flow), BarFold::Bare);
        assert_eq!(bar_fold(px(211.), offer), BarFold::Bare);
        assert_eq!(bar_fold(px(317.), offer), BarFold::Bare);
        assert_eq!(bar_fold(px(318.), offer), BarFold::Flow);
        assert_eq!(bar_fold(px(246.), flow), BarFold::Flow);
        // Idle, the chips fold nothing: there they cut the hint.
        assert_eq!(bar_fold(px(430.), BarLoad { working: false, ..both }), BarFold::None);
    }

    #[test]
    fn the_bar_settles_on_one_fold_with_a_flow_this_chat_picked() {
        // "Flock (default)" with its gap, and "· this chat" with its own,
        // which the chip shows only on an unfolded bar.
        let (chip, label) = (px(127.), px(62.));
        for offer in [false, true] {
            for width in 150..1200 {
                let width = px(width as f32);
                // The fold the bar takes from the chip as drawn at `drawn`.
                let fold_from = |drawn: BarFold| {
                    let measured = if shows_this_chat(drawn) { chip + label } else { chip };
                    bar_fold(width, BarLoad { flow: flow_charge(measured, || label, true, drawn), offer, ..WORKING })
                };
                let settled = fold_from(BarFold::None);
                for drawn in [BarFold::Effort, BarFold::Modes, BarFold::Flow, BarFold::Bare] {
                    assert_eq!(fold_from(drawn), settled, "a {width:?} bar, the chip drawn at {drawn:?}");
                }
            }
        }
    }
}
