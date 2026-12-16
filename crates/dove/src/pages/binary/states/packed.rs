//! State 5: the file looks packed (see `dove_binary::wire::entropy` for the
//! measure and its thresholds). Dove says so, shows how random each such
//! section is, and offers the two ways to see the real code: run the entry
//! in the emulator until it jumps into code it wrote, or debug the program
//! and save the unpacked memory.

use dove_binary::wire::entropy::Packed;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::{WIDTH, banner, paragraph, stopped::thousands};
use crate::theme::Tokens;

/// Width of a section's entropy bar.
const BAR_WIDTH: f32 = 160.;

/// `Only 12 functions were found in 2.1 MB of code, and .text is almost
/// random. …`
pub fn summary(packed: &Packed, size: &str) -> String {
    let found = match packed.functions {
        1 => "Only 1 function was found".to_owned(),
        n => format!("Only {} functions were found", thousands(n)),
    };
    let names: Vec<&str> = packed.random.iter().map(|(name, _)| name.as_str()).collect();
    let random = match names.as_slice() {
        [one] => format!("{one} is almost random"),
        [rest @ .., last] => format!("{} and {last} are almost random", rest.join(", ")),
        [] => String::new(),
    };
    format!("{found} in {size} of code, and {random}. Most of the code is compressed and unpacks itself when it runs.")
}

/// `7.9 of 8`.
pub fn bits_label(bits: f64) -> String {
    format!("{bits:.1} of 8")
}

/// The state's block. `size` is the code's size in words (`2.1 MB`).
pub fn render(
    packed: &Packed,
    size: &str,
    t: &Tokens,
    emulate: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    debug: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let sections = packed.random.iter().map(|(name, bits)| {
        let fill = (*bits / 8.).clamp(0., 1.) as f32 * BAR_WIDTH;
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(4.))
            .child(div().font_family(t.mono_font.clone()).text_size(px(12.)).line_height(px(16.)).text_color(t.text).child(name.clone()))
            .child(
                div()
                    .w(px(BAR_WIDTH))
                    .h(px(5.))
                    .rounded(px(3.))
                    .bg(t.veil(0x14))
                    .child(div().w(px(fill)).h_full().rounded(px(3.)).bg(t.yellow)),
            )
            .child(div().text_size(px(11.5)).text_color(t.yellow).child(bits_label(*bits)))
    });
    let action = |id: &'static str, icon: IconName, label: &'static str| {
        let hover = t.text;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(7.))
            .cursor_pointer()
            .text_size(px(12.))
            .line_height(px(15.))
            .text_color(t.text_secondary)
            .hover(move |style| style.text_color(hover))
            .child(Icon::new(icon).size(px(13.)).text_color(t.text_muted))
            .child(label)
    };
    div()
        .flex()
        .flex_col()
        .w(px(WIDTH))
        .gap(px(10.))
        .child(banner(t.yellow, IconName::TriangleAlert, 12., "This file looks packed", t).child(paragraph(summary(packed, size), t)))
        .children(sections)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(2.))
                .px(px(4.))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_secondary)
                        .child("What you can do"),
                )
                .child(
                    action("binary-packed-emulate", IconName::Play, "Run the entry in the emulator until it jumps into new code")
                        .on_click(emulate),
                )
                .child(action("binary-packed-debug", IconName::Bug, "Or debug it and save the unpacked memory as a file").on_click(debug)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn the_banner_says_how_few_and_which_sections() {
        let packed = Packed { functions: 12, code_bytes: 2_200_000, random: vec![(".text".into(), 7.93)] };
        assert_eq!(
            summary(&packed, "2.1 MB"),
            "Only 12 functions were found in 2.1 MB of code, and .text is almost random. Most of the code is compressed and unpacks itself when it runs."
        );
        let two = Packed { functions: 1, code_bytes: 1, random: vec![("UPX1".into(), 7.9), (".text".into(), 7.4)] };
        assert!(summary(&two, "1 MB").starts_with("Only 1 function was found in 1 MB of code, and UPX1 and .text are almost random."));
        assert_eq!(bits_label(7.93), "7.9 of 8");
    }
}
