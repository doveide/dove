//! The agents panel with no model connected ("Code tab · empty, loading
//! and error states" › "Agents panel · no model connected"): pick where AI
//! runs — sign in with a Claude or ChatGPT subscription, browse API-key and
//! other providers, or run on a local model server found on this machine.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use crate::{
    kit::Btn,
    tasks::{self, LocalModel},
    theme::{Tokens, with_alpha},
};

/// The panel's whole face while no model is connected.
pub(super) fn render(local: Option<LocalModel>, t: &Tokens) -> AnyElement {
    let header = h_flex()
        .flex_none()
        .w_full()
        .h(px(44.))
        .gap(px(8.))
        .px(px(14.))
        .border_b_1()
        .border_color(t.border_subtle)
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Ask AI"));
    let empty = v_flex()
        .w_full()
        .items_center()
        .gap(px(10.))
        .pt(px(18.))
        .px(px(16.))
        .pb(px(10.))
        .child(
            div()
                .size(px(40.))
                .rounded(px(12.))
                .bg(with_alpha(t.purple, 0x1f))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple)),
        )
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Connect a model"))
        .child(
            div()
                .w(px(240.))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text_muted)
                .child("Pick where AI runs. You can change it any time."),
        );
    // Add a provider over the window on `provider`'s Connect step ("Paste a
    // key").
    let connect = |provider: &'static str| {
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            crate::ai::dialog::open(crate::ai::dialog::Dialog::connect(provider.into()), window, cx);
        }
    };
    let found_local = local.is_some();
    let (found, local_button) = match local {
        Some(local) => {
            let id = local.id.clone();
            (
                div().text_size(px(11.5)).text_color(t.green).child(local.found),
                Btn::new("no-model-use", "Use").outline().on_click(move |_, _, cx| tasks::use_model(id.clone(), cx)),
            )
        }
        None => (
            div().text_size(px(11.5)).text_color(t.text_muted).child("Ollama, LM Studio or llama.cpp"),
            Btn::new("no-model-rescan", "Look again").outline().on_click(|_, _, cx| tasks::load_models(cx)),
        ),
    };
    let providers = v_flex()
        .w_full()
        .gap(px(6.))
        .px(px(14.))
        .child(provider(
            Icon::default().path(crate::chrome::provider_logo::logo("anthropic/", Some("anthropic")).unwrap_or_default()).size(px(12.)),
            "Claude (Pro/Max)",
            div().text_size(px(11.5)).text_color(t.text_muted).child("Sign in with your plan"),
            Btn::new("no-model-anthropic-signin", "Sign in").primary().on_click(connect("anthropic")),
            false,
            t,
        ))
        .child(provider(
            Icon::default().path(crate::chrome::provider_logo::logo("openai/", Some("openai")).unwrap_or_default()).size(px(12.)),
            "ChatGPT (Plus/Pro)",
            div().text_size(px(11.5)).text_color(t.text_muted).child("Sign in with your plan"),
            Btn::new("no-model-codex-signin", "Sign in").outline().on_click(connect("openai-codex")),
            false,
            t,
        ))
        .child(provider(
            Icon::new(IconName::Key).size(px(14.)),
            "API key or other provider",
            div().text_size(px(11.5)).text_color(t.text_muted).child("Anthropic, OpenAI, Gemini, Copilot…"),
            Btn::new("no-model-catalog", "Browse").outline().on_click(|_, window, cx| {
                crate::ai::dialog::open(crate::ai::dialog::Dialog::catalog(), window, cx);
            }),
            false,
            t,
        ))
        .child(provider(Icon::new(IconName::Bot).size(px(19.)), "On this computer", found, local_button, found_local, t));
    let note = div()
        .w_full()
        .pt(px(10.))
        .px(px(16.))
        .text_size(px(11.5))
        .line_height(px(16.))
        .text_color(t.text_muted)
        .child("Your code is sent only to the one you pick, and only when you ask.");
    v_flex().size_full().bg(t.chrome_bg).child(header).child(empty).child(providers).child(note).into_any_element()
}

/// One provider's card: its mark, name and what it offers, and its button.
fn provider(icon: Icon, name: &'static str, detail: Div, button: Btn, found: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .gap(px(9.))
        .py(px(9.))
        .px(px(10.))
        .rounded(px(9.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(if found { with_alpha(t.green, 0x59) } else { t.border_subtle })
        .child(icon.text_color(t.text))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                // The design's 15px and 14px lines: a 51px card.
                .child(div().text_size(px(12.5)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                .child(detail.line_height(px(14.)).truncate()),
        )
        .child(button)
}
