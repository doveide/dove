//! The review bar, pinned under the diff: how many comments there are,
//! how many wait to be sent, and the change's two ends: Send the review,
//! or Keep the change. While a review goes out it says so; once it went,
//! it follows the agent ("Sent 2 to Worker · working 0:04", Watch Worker).

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ReviewThreads,
    card::{Tone, action, pill},
};
use crate::{
    changes::{Act, Actions},
    chrome::confirm::Confirm,
    theme::tokens,
};

/// The bar's height, under its hairline.
const BAR_HEIGHT: f32 = 48.;

/// "0:04", "12:30": how long since `since`.
pub(super) fn clock(since: std::time::Instant) -> String {
    let seconds = since.elapsed().as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// "1 comment", "2 comments".
fn comments(count: usize) -> String {
    if count == 1 { "1 comment".to_string() } else { format!("{count} comments") }
}

impl ReviewThreads {
    /// The review bar.
    pub fn bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let counts = self.review.counts();
        let drafts = self.review.threads().iter().filter(|thread| thread.state == dove_review::ThreadState::Draft).count();
        let keeps = self.set.read(cx).actions() == Actions::KeepUndo && !self.set.read(cx).files().is_empty();
        let part = self.set.read(cx).shows_part().then(|| self.set.read(cx).range()).flatten();
        // The latest message about threads still being answered.
        let flight = self.doc.read(cx).flights.last().map(|flight| {
            (flight.agent.clone(), flight.threads.len(), flight.sending(), flight.working.unwrap_or(flight.sent), flight.working.is_some())
        });
        let sending = counts.pending == 0 && flight.as_ref().is_some_and(|(_, _, sending, ..)| *sending);
        let following = counts.pending == 0 && part.is_none() && flight.is_some() && !sending;

        let mut icon = Icon::new(IconName::MessagesSquare).size(px(14.)).text_color(t.text_secondary);
        let left = if let Some(range) = part {
            let edits = if range.first == range.last {
                format!("Edit {} of {}", range.first, range.total)
            } else {
                format!("Edits {}\u{2013}{} of {}", range.first, range.last, range.total)
            };
            h_flex().gap(px(8.)).min_w_0().child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child(edits)).child(
                div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child("\u{b7} The threads are on the whole change"),
            )
        } else if let (true, Some((agent, count, ..))) = (sending, &flight) {
            h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child(comments(counts.comments)))
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(format!(
                    "{} going to {} as one message",
                    comments(*count),
                    agent.name
                )))
        } else if let (true, Some((agent, count, _, since, working))) = (following, &flight) {
            icon = Icon::new(IconName::CircleCheck).size(px(14.)).text_color(t.status_done);
            // The clock counts from the message going out, then from the
            // agent starting on it.
            let pill_label = if *working { "working" } else { "sent" };
            h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(
                    div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child(format!("Sent {count} to {}", agent.name)),
                )
                .child(pill(pill_label, t.accent, &t))
                .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(clock(*since)))
                .when(counts.to_check > 0, |this| this.child(pill(format!("{} to check", counts.to_check), t.warning, &t)))
        } else if counts.comments == 0 && drafts == 0 {
            h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child("No comments yet"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child("\u{b7} Press C on a line, or drag in the lane"),
                )
        } else {
            h_flex()
                .gap(px(8.))
                .min_w_0()
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).child(comments(counts.comments)))
                .when(counts.pending > 0, |this| this.child(pill(format!("{} pending", counts.pending), t.text_secondary, &t)))
                .when(counts.to_check > 0, |this| this.child(pill(format!("{} to check", counts.to_check), t.warning, &t)))
                .when(counts.findings > 0, |this| {
                    this.child(pill(
                        if counts.findings == 1 { "1 finding".to_string() } else { format!("{} findings", counts.findings) },
                        t.warning,
                        &t,
                    ))
                })
                .when(counts.outdated > 0, |this| this.child(pill(format!("{} outdated", counts.outdated), t.text_muted, &t)))
                .when(drafts > 0, |this| {
                    this.child(pill(if drafts == 1 { "1 draft".to_string() } else { format!("{drafts} drafts") }, t.accent, &t))
                })
        };

        let agents = self.review.pending_by_agent();
        let send_label = match agents.as_slice() {
            [] => "Send review".to_string(),
            [(agent, count)] => format!("Send {count} to {}", agent.name),
            many => format!("Send {} to {} agents", many.iter().map(|(_, count)| count).sum::<usize>(), many.len()),
        };
        let main = if part.is_some() {
            action("review-whole", Some(IconName::Undo2), "Back to the whole change", None, Tone::Neutral, true, &t)
                .h(px(28.))
                .rounded(px(8.))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.view_whole(cx)))
        } else if let (true, Some((agent, count, ..))) = (sending, &flight) {
            action(
                "review-send",
                Some(IconName::LoaderCircle),
                format!("Sending {count} to {}", agent.name),
                Some(concat!(crate::actions::secondary_name!(), " Shift Enter")),
                Tone::Primary,
                true,
                &t,
            )
            .h(px(28.))
            .rounded(px(8.))
            .opacity(0.55)
        } else if let (true, Some((agent, ..))) = (following, &flight) {
            let watched = agent.clone();
            action("review-watch", Some(IconName::Eye), format!("Watch {}", agent.name), None, Tone::Neutral, true, &t)
                .h(px(28.))
                .rounded(px(8.))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.watch_agent(&watched, cx)))
        } else {
            let ready = !agents.is_empty();
            action(
                "review-send",
                Some(IconName::Send),
                send_label,
                Some(concat!(crate::actions::secondary_name!(), " Shift Enter")),
                Tone::Primary,
                ready,
                &t,
            )
            .h(px(28.))
            .rounded(px(8.))
            .when(!ready, |this| {
                this.tooltip(|window, cx| Tooltip::new("Add a comment to the review first (Enter in the composer)").build(window, cx))
            })
            .when(ready, |this| this.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_review(false, window, cx))))
        };
        let keep = keeps.then(|| {
            let primary = counts.pending == 0 && !following && !sending;
            action(
                "review-keep",
                None,
                "Keep",
                Some(concat!(crate::actions::secondary_name!(), " Y")),
                if primary { Tone::Primary } else { Tone::Ghost },
                !sending,
                &t,
            )
            .h(px(28.))
            .rounded(px(8.))
            .when(!primary, |this| this.border_1().border_color(t.border_strong).when(!sending, |this| this.text_color(t.text)))
            .when(!sending, |this| this.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.keep(window, cx))))
        });
        h_flex()
            .id("review-bar")
            .flex_none()
            .h(px(BAR_HEIGHT))
            .pl(px(16.))
            .pr(px(10.))
            .gap(px(8.))
            .border_t_1()
            .border_color(t.text.opacity(0.07))
            .bg(t.text.opacity(0.024))
            .overflow_hidden()
            .child(icon.flex_none())
            .child(left.overflow_hidden())
            .child(div().flex_1())
            .child(main)
            .children(keep)
            .into_any_element()
    }

    /// Keep the whole change; with comments never sent or answers never
    /// checked, ask first.
    pub fn keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let counts = self.review.counts();
        if !counts.keep_asks_first() {
            self.keep_now(cx);
            return;
        }
        let question = match (counts.unsent, counts.to_check) {
            (1, 0) => "1 comment was never sent. Keep anyway?".to_string(),
            (unsent, 0) => format!("{unsent} comments were never sent. Keep anyway?"),
            (0, 1) => "1 answer was never checked. Keep anyway?".to_string(),
            (0, to_check) => format!("{to_check} answers were never checked. Keep anyway?"),
            (unsent, to_check) => format!("{unsent} comments were never sent and {to_check} answers never checked. Keep anyway?"),
        };
        let answer = Confirm::new(question).choice("Keep").cancel("Cancel").ask(window, cx);
        let this = cx.entity();
        window
            .spawn(cx, async move |cx| {
                if let Some(0) = answer.await {
                    this.update(cx, |this, cx| this.keep_now(cx));
                }
            })
            .detach();
    }

    fn keep_now(&mut self, cx: &mut Context<Self>) {
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.act_on_everything(Act::Keep, cx));
        }
        self.edit(cx, |review| review.change_kept());
        cx.notify();
    }
}
