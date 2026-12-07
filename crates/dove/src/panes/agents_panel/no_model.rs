//! The agents panel with no model connected ("Code tab · empty, loading
//! and error states" › "Agents panel · no model connected"): first run,
//! pick where AI runs. Sign in starts Anthropic's sign-in and Add API key
//! OpenAI's key field, both in Settings › Providers; Use runs tasks on the
//! model server found on this machine.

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
        .border_color(t.veil(0x0f))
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
    // Settings › Providers with `provider`'s sign-in (or key field) started.
    let connect = |provider: &'static str, key: bool| {
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
            window.defer(cx, move |window, cx| workspace.update(cx, |workspace, cx| workspace.connect_provider(provider, key, window, cx)));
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
            "Anthropic",
            div().text_size(px(11.5)).text_color(t.text_muted).child("Claude models"),
            Btn::new("no-model-sign-in", "Sign in").primary().on_click(connect("anthropic", false)),
            false,
            t,
        ))
        .child(provider(
            Icon::new(IconName::Globe).size(px(15.)),
            "OpenAI",
            div().text_size(px(11.5)).text_color(t.text_muted).child("GPT models"),
            Btn::new("no-model-key", "Add API key").outline().on_click(connect("openai", true)),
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
    v_flex()
        .size_full()
        .bg(t.chrome_bg)
        .child(header)
        .child(empty)
        .child(providers)
        .child(note)
        .into_any_element()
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
        .border_color(if found { with_alpha(t.green, 0x59) } else { t.veil(0x14) })
        .child(icon.text_color(t.text))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                .child(detail.truncate()),
        )
        .child(button)
}
