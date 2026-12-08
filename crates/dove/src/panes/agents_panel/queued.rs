//! Prompts sent while a task works wait in its queue until the turn ends
//! (`AgentSession::prompt`). They show under the last turn as your own
//! messages, dimmed, each with "Send now" (it steers the running turn, as
//! the old composer's queue row did) and ×, so a waiting prompt is never out
//! of sight or out of reach. Drawn in the chat's language: a right-aligned
//! blue bubble at a lower alpha, the row under it like a message's
//! "Not sent · Retry  Edit".

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::AgentSession,
    kit::{Control as _, IconBtn},
    theme::{Tokens, with_alpha},
};

/// The queued prompts of `session`, oldest first, above the composer;
/// `None` when nothing waits.
pub(super) fn queued_rows(session: &Entity<AgentSession>, t: &Tokens, cx: &App) -> Option<AnyElement> {
    let queue = session.read(cx).queue();
    if queue.is_empty() {
        return None;
    }
    let rows = queue.iter().enumerate().map(|(ix, queued)| {
        let (send, remove) = (session.clone(), session.clone());
        let said = SharedString::from(queued.text.trim().to_string());
        let attached = queued.attachments.len();
        let bubble = v_flex()
            .w(px(250.))
            .gap(px(4.))
            .py(px(8.))
            .px(px(11.))
            .rounded(px(10.))
            .bg(with_alpha(t.blue, 0x14))
            .border_1()
            .border_color(with_alpha(t.blue, 0x33))
            .child(div().max_h(px(54.)).overflow_hidden().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(said))
            .when(attached > 0, |this| {
                let label = if attached == 1 { "1 attachment".to_string() } else { format!("{attached} attachments") };
                this.child(
                    h_flex()
                        .gap(px(4.))
                        .child(Icon::new(IconName::Paperclip).size(px(11.)).text_color(t.text_muted))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(label)),
                )
            });
        let bar = h_flex()
            .gap(px(8.))
            .child(Icon::new(IconName::Clock).size(px(12.)).text_color(t.text_muted))
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Queued · sends when this turn ends"))
            .child(
                div()
                    .id(("queued-send-now", ix))
                    .control(accesskit::Role::Button, "Send now", t)
                    .text_size(px(12.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .child("Send now")
                    .on_click(move |_, _, cx| send.update(cx, |session, cx| session.send_queued_now(ix, cx))),
            )
            .child(IconBtn::new(("queued-remove", ix), IconName::X).size(18., 12.).radius(4.).tooltip("Remove from the queue").on_click(move |_, _, cx| {
                remove.update(cx, |session, cx| {
                    session.take_queued(ix, cx);
                });
            }));
        v_flex().w_full().items_end().gap(px(6.)).child(bubble).child(bar)
    });
    Some(v_flex().id("queued-prompts").flex_none().w_full().px(px(14.)).pb(px(10.)).gap(px(10.)).children(rows).into_any_element())
}
