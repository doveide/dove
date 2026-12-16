//! Calls for the Binary view's code views: a tool called until it answers
//! (the engine preparing an index or busy answers later), and the states
//! every view shows while it waits or after it failed.

use std::time::Duration;

use dove_binary::{
    Client,
    wire::{
        Preparing,
        settle::{Settled, settle},
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use serde_json::Value;

use crate::{
    kit::{self, Btn},
    theme::{Tokens, with_alpha},
};

/// The longest wait between two calls while the engine prepares.
const LONGEST_WAIT: Duration = Duration::from_secs(1);

/// Call `tool` until it answers. `waiting` hears each `preparing` reply.
pub async fn call(
    client: &Client,
    tool: &str,
    arguments: Value,
    executor: &BackgroundExecutor,
    mut waiting: impl FnMut(Option<Preparing>),
) -> Result<Value, SharedString> {
    let mut wait = Duration::ZERO;
    loop {
        match settle(client.call(tool, arguments.clone()).await) {
            Settled::Answer(reply) => return Ok(reply),
            Settled::Again { after_ms, preparing } => {
                waiting(preparing);
                // A quick `preparing` answer backs off; `busy` says how long.
                wait = (wait * 2).max(Duration::from_millis(after_ms)).min(LONGEST_WAIT);
                executor.timer(wait).await;
            }
            Settled::TooLarge(refusal) => {
                return Err(dove_binary::wire::common::reply_message(&refusal, "The answer was larger than a reply can hold.").into());
            }
            Settled::Failed(message) => return Err(message.into()),
        }
    }
}

/// What preparing says, for a line under a spinner.
pub fn preparing_label(preparing: Option<&Preparing>) -> Option<String> {
    let preparing = preparing?;
    let stage = preparing.stage.as_deref().map(|stage| stage.replace('_', " "));
    let percent = preparing.progress.map(|progress| format!("{:.0}%", (progress * 100.).clamp(0., 100.)));
    match (stage, percent) {
        (Some(stage), Some(percent)) => Some(format!("Analyzing: {stage}, {percent}")),
        (Some(stage), None) => Some(format!("Analyzing: {stage}")),
        (None, Some(percent)) => Some(format!("Analyzing: {percent}")),
        (None, None) => Some("Analyzing the binary".to_owned()),
    }
}

/// A spinner with what is happening, centred.
pub fn progress(id: impl Into<ElementId>, title: SharedString, detail: Option<String>, t: &Tokens) -> Stateful<Div> {
    v_flex()
        .id(id)
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .child(
            h_flex()
                .gap(px(8.))
                .child(kit::spinner(14., t.text_muted))
                .child(div().text_size(px(12.5)).text_color(t.text_secondary).child(title)),
        )
        .children(detail.map(|detail| div().text_size(px(12.)).text_color(t.text_muted).child(detail)))
}

/// Why a view has nothing to show, with Zword's message and a Retry.
pub fn failure(
    id: impl Into<ElementId>,
    title: SharedString,
    message: SharedString,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    t: &Tokens,
) -> Stateful<Div> {
    v_flex().id(id).size_full().items_center().justify_center().px(px(24.)).child(
        v_flex()
            .max_w(px(460.))
            .gap(px(8.))
            .p(px(14.))
            .rounded(px(10.))
            .border_1()
            .border_color(with_alpha(t.danger, 0x55))
            .bg(with_alpha(t.danger, 0x14))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(t.danger))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title)),
            )
            .child(div().text_size(px(12.5)).line_height(px(18.)).text_color(t.text_secondary).child(message))
            .child(h_flex().pt(px(4.)).child(Btn::new("retry", "Try again").outline().small().on_click(retry))),
    )
}

/// An address as the listings write it: hexadecimal, no prefix.
pub fn address_label(address: u64) -> String {
    format!("{address:x}")
}

/// Instruction bytes from hex digits, two by two with spaces; long runs are
/// cut to `most` bytes and end with `…`.
pub fn spaced_bytes(hex: &str, most: usize) -> String {
    let digits: Vec<u8> = hex.bytes().filter(u8::is_ascii_hexdigit).collect();
    let pairs = digits.chunks(2).filter(|pair| pair.len() == 2);
    let count = digits.len() / 2;
    let mut out = String::with_capacity(most * 3 + 3);
    for (index, pair) in pairs.take(most).enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push(pair[0].to_ascii_lowercase() as char);
        out.push(pair[1].to_ascii_lowercase() as char);
    }
    if count > most {
        out.push_str(" …");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn bytes_are_spaced_and_cut() {
        assert_eq!(spaced_bytes("4883F8FF", 8), "48 83 f8 ff");
        assert_eq!(spaced_bytes("48 83 f8", 8), "48 83 f8");
        assert_eq!(spaced_bytes("0f84df000000", 4), "0f 84 df 00 …");
        assert_eq!(spaced_bytes("", 4), "");
    }

    #[test]
    fn preparing_says_what_and_how_far() {
        let preparing = Preparing { progress: Some(0.426), stage: Some("function_index".to_owned()) };
        assert_eq!(preparing_label(Some(&preparing)).as_deref(), Some("Analyzing: function index, 43%"));
        assert_eq!(preparing_label(Some(&Preparing::default())).as_deref(), Some("Analyzing the binary"));
        assert_eq!(preparing_label(None), None);
    }
}
