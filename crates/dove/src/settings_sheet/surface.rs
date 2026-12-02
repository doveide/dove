//! What the Providers and Models & roles pages share: provider marks, the
//! row chips and buttons of their cards, and number formats. Sizes and
//! colours are the FigCraft frames'
//! (`design/code/frame-settings-providers-ivory.html`,
//! `design/code/frame-settings-models-roles-ivory.html`).

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_llm::catalog::discovery;

use super::{ROW_IN, ROW_LIFT};
use crate::{motion, theme::Tokens};

/// Brand glyphs fill 58% of their tile in every frame (9.28 of 16).
const GLYPH: f32 = 0.58;
/// Square tiles round their corners by 28% (7.84 of 28).
const TILE_RADIUS: f32 = 0.28;

/// `element` fading and lifting in as the `index`th row, as the settings
/// pages' rows do; `generation` replays it.
pub(super) fn enter(
    element: impl IntoElement,
    id: &'static str,
    generation: u64,
    index: &mut usize,
    cx: &App,
) -> AnyElement {
    let delay = motion::stagger(*index, cx);
    let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
    let id = ElementId::NamedInteger(id.into(), (generation << 16) | *index as u64);
    *index += 1;
    div()
        .relative()
        .flex_none()
        .w_full()
        .child(element)
        .with_animation(id, Animation::new(total), move |wrapper, t| {
            let t = motion::delayed(t, delay, total);
            let eased = 1. - (1. - t).powi(5);
            wrapper.opacity(eased).top(px(ROW_LIFT * (1. - eased)))
        })
        .into_any_element()
}

/// A brand mark: its glyph, drawn in `ink` on a `tile`.
#[derive(Clone, Copy)]
pub(super) struct Mark {
    glyph: &'static str,
    tile: u32,
    ink: u32,
}

const OPENAI: Mark = Mark { glyph: "icons/providers/openai.svg", tile: 0x0d0d0d, ink: 0xffffff };
const ANTHROPIC: Mark = Mark { glyph: "icons/providers/anthropic.svg", tile: 0x191919, ink: 0xf0eee6 };
const OPENROUTER: Mark = Mark { glyph: "icons/providers/openrouter.svg", tile: 0x6467f2, ink: 0xffffff };
const OLLAMA: Mark = Mark { glyph: "icons/providers/ollama.svg", tile: 0xffffff, ink: 0x1f1b16 };

/// A provider's mark, for the providers dove has a glyph for (and the
/// catalog's other ids for the same service: the headless ChatGPT login,
/// Anthropic's API beside the Claude subscription, Ollama Cloud).
pub(super) fn provider_mark(provider: &str) -> Option<Mark> {
    match provider {
        "openai" | "openai-codex" | "openai-codex-device" => Some(OPENAI),
        "anthropic" | "anthropic-api" => Some(ANTHROPIC),
        "openrouter" => Some(OPENROUTER),
        discovery::OLLAMA | "ollama-cloud" => Some(OLLAMA),
        _ => None,
    }
}

/// Google's providers, drawn with Gemini's star.
fn is_google(provider: &str) -> bool {
    matches!(provider, "google" | "google-gemini-cli" | "google-antigravity" | "google-vertex")
}

/// The hue of a provider without a mark: one of the avatar hues, the same
/// for the same id on every launch.
pub(super) fn initial_hue(provider: &str, t: &Tokens) -> Hsla {
    // FNV-1a: stable across builds, unlike the std hasher.
    let hash = provider.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    t.avatars[hash as usize % t.avatars.len()]
}

/// `provider`'s tile: its mark (round, or with the frames' 28% corners),
/// Gemini's star on white, a plug for an OpenAI-compatible endpoint, or the
/// name's initial on the provider's hue.
pub(super) fn provider_tile(provider: &str, name: &str, size: f32, round: bool, t: &Tokens) -> Div {
    let tile = div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .map(|tile| if round { tile.rounded_full() } else { tile.rounded(px(size * TILE_RADIUS)) });
    if is_google(provider) {
        return tile
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(t.border_strong)
            .child(Icon::new(IconName::Sparkle).size(px(size * 0.6)).text_color(rgb(0x9b72cb)));
    }
    if provider == "openai-compatible" {
        return tile
            .bg(t.raised_bg)
            .child(Icon::new(IconName::Plug).size(px(size * 0.5)).text_color(t.text_secondary));
    }
    match provider_mark(provider) {
        Some(mark) => tile
            .bg(rgb(mark.tile))
            .child(svg().path(mark.glyph).size(px(size * GLYPH)).text_color(rgb(mark.ink))),
        None => {
            let initial: String =
                name.chars().find(|c| c.is_alphanumeric()).into_iter().flat_map(char::to_uppercase).collect();
            tile.bg(initial_hue(provider, t))
                .text_color(t.on_primary)
                .text_size(px(size * 0.45))
                .font_weight(FontWeight::SEMIBOLD)
                .child(initial)
        }
    }
}

/// A card row's small bordered button (Sign in, Add key, Cancel); callers
/// add the click.
pub(super) fn row_button(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(7.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .text_size(px(12.))
        .text_color(t.text)
        .child(label.into())
}

/// The accent button that commits an expanded row (Save key); dimmed and
/// inert unless `enabled`.
pub(super) fn accent_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.accent.opacity(0.88);
    div()
        .id(id)
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(t.accent)
        .text_size(t.row_size)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .child(label.into())
        .map(|button| if enabled { button.cursor_pointer().hover(move |style| style.bg(hover)) } else { button.opacity(0.45) })
}

/// A page's foot note: an icon and muted text.
pub(super) fn foot_note(icon: IconName, text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .w_full()
        .gap(px(8.))
        .child(div().flex_none().pt(px(2.)).child(Icon::new(icon).size(px(13.)).text_color(t.text_muted)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(t.text_muted)
                .child(text.into()),
        )
}

/// `1235` → `1,235`.
pub(super) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// USD per million tokens as the frames write it: `5`, `1.25`, `0.5`.
pub(super) fn per_million(usd: f64) -> String {
    let text = format!("{usd:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `localhost:11434` from `http://localhost:11434/v1`.
pub(super) fn host(base_url: &str) -> &str {
    let rest = base_url.split_once("://").map_or(base_url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

/// `1 model`, `305 models`.
pub(super) fn models_label(n: usize) -> String {
    match n {
        1 => "1 model".to_string(),
        n => format!("{} models", thousands(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    #[test]
    fn formats_numbers_as_the_frames() {
        assert_eq!(thousands(1235), "1,235");
        assert_eq!(thousands(16), "16");
        assert_eq!(per_million(5.), "5");
        assert_eq!(per_million(1.25), "1.25");
        assert_eq!(per_million(0.5), "0.5");
        assert_eq!(host("http://localhost:11434/v1"), "localhost:11434");
        assert_eq!(host("127.0.0.1:1234"), "127.0.0.1:1234");
        assert_eq!(models_label(1), "1 model");
        assert_eq!(models_label(305), "305 models");
    }

    #[test]
    fn providers_wear_their_marks() {
        assert_eq!(provider_mark("openai-codex").map(|mark| mark.glyph), Some(OPENAI.glyph));
        assert_eq!(provider_mark("anthropic").map(|mark| mark.glyph), Some(ANTHROPIC.glyph));
        assert!(provider_mark("google").is_none());
        // The catalog's other ids for the same service wear its mark.
        assert_eq!(provider_mark("openai-codex-device").map(|mark| mark.glyph), Some(OPENAI.glyph));
        assert_eq!(provider_mark("anthropic-api").map(|mark| mark.glyph), Some(ANTHROPIC.glyph));
        assert_eq!(provider_mark("ollama-cloud").map(|mark| mark.glyph), Some(OLLAMA.glyph));
        assert!(is_google("google-antigravity") && is_google("google-gemini-cli") && !is_google("zai"));
    }
}
