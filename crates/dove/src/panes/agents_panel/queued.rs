//! Prompts sent while a task works wait in its queue until the turn ends
//! (`AgentSession::prompt`). They show over the chat box (frame cell "Type
//! while it works"): "Queued  also update the README", and under it
//! "sends when this answer ends", Send now (it steers the running turn),
//! Edit (back into the box) and Remove, so a waiting prompt is never out of
//! sight or out of reach. Under the box while the turn runs: "Enter queues
//! · Ctrl+Enter sends now · Esc asks to stop".

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::AgentSession,
    kit::{Control as _, IconBtn},
    panes::agent::composer::Composer,
    theme::{Tokens, with_alpha},
};

/// The queued prompts of `session`, oldest first, above the chat box;
/// `None` when nothing waits.
pub(super) fn queued_rows(session: &Entity<AgentSession>, composer: &Entity<Composer>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let queue = session.read(cx).queue();
    if queue.is_empty() {
        return None;
    }
    let rows = queue.iter().enumerate().map(|(ix, queued)| {
        let (send, edit, remove, composer) = (session.clone(), session.clone(), session.clone(), composer.clone());
        let said = SharedString::from(queued.text.trim().to_string());
        let attached = queued.attachments.len();
        let first = h_flex()
            .w_full()
            .items_start()
            .gap(px(7.))
            .child(
                div()
                    .flex_none()
                    .mt(px(1.))
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(8.))
                    .bg(with_alpha(t.blue, 0x29))
                    .text_size(px(10.5))
                    .line_height(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.blue)
                    .child("Queued"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .max_h(px(34.))
                    .overflow_hidden()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text)
                    .child(said),
            )
            .when(attached > 0, |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .gap(px(4.))
                        .child(Icon::new(IconName::Paperclip).size(px(11.)).text_color(t.text_muted))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(attached.to_string()))),
                )
            });
        let second = h_flex()
            .w_full()
            .gap(px(9.))
            .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(t.text_muted).child("sends when this answer ends"))
            .child(
                div()
                    .id(("queued-send-now", ix))
                    .control(accesskit::Role::Button, "Send now", t)
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .child("Send now")
                    .on_click(move |_, _, cx| send.update(cx, |session, cx| session.send_queued_now(ix, cx))),
            )
            .child(IconBtn::new(("queued-edit", ix), IconName::Pencil).size(18., 13.).radius(4.).tooltip("Edit").on_click(
                move |_, window, cx| {
                    let Some(queued) = edit.update(cx, |session, cx| session.take_queued(ix, cx)) else { return };
                    composer.update(cx, |composer, cx| {
                        composer.restore(queued.text, queued.attachments, window, cx);
                        composer.focus(window, cx);
                    });
                },
            ))
            .child(
                IconBtn::new(("queued-remove", ix), IconName::Trash).size(18., 13.).radius(4.).tooltip("Remove from the queue").on_click(
                    move |_, _, cx| {
                        remove.update(cx, |session, cx| {
                            session.take_queued(ix, cx);
                        });
                    },
                ),
            );
        v_flex()
            .w_full()
            .gap(px(6.))
            .py(px(7.))
            .px(px(9.))
            .rounded(px(8.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .child(first)
            .child(second)
    });
    Some(v_flex().id("queued-prompts").flex_none().w_full().px(px(10.)).pb(px(8.)).gap(px(8.)).children(rows).into_any_element())
}

/// "Enter queues · Ctrl+Enter sends now · Esc asks to stop", under the box
/// while a turn runs.
pub(super) fn hint(t: &Tokens) -> AnyElement {
    div()
        .flex_none()
        .w_full()
        .mt(px(-2.))
        .pb(px(8.))
        .flex()
        .justify_center()
        .text_size(px(11.))
        .text_color(t.text_muted)
        .child(concat!("Enter queues · ", crate::actions::secondary_name!(), "+Enter sends now · Esc asks to stop"))
        .into_any_element()
}
