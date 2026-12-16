//! The Overview's parts (frame A2): cards with an icon, a title and a
//! count over their rows, facts (a label column and a value), the thin
//! bars of the tables, and how numbers read.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Tokens;

/// Width of a fact's label column.
const LABEL_WIDTH: f32 = 110.;

/// A card: its head (icon, title, count) over its rows, `gap` apart.
pub fn card(icon: IconName, title: &'static str, count: Option<String>, gap: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(gap))
        .pt(px(12.))
        .px(px(14.))
        .pb(px(14.))
        .rounded(px(10.))
        .bg(t.veil(0x08))
        .border_1()
        .border_color(t.veil(0x14))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(15.))
                .gap(px(7.))
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_muted))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title))
                .when_some(count, |this, count| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(count))),
        )
}

/// A fact's row: its label, then `value`.
pub fn fact_row(label: impl Into<SharedString>, value: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .w_full()
        .h(px(22.))
        .gap(px(10.))
        .child(div().flex_none().w(px(LABEL_WIDTH)).text_size(px(12.)).text_color(t.text_muted).child(label.into()))
        .child(value)
}

/// A fact's value in the UI font, in `color`.
pub fn value(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(color).child(text.into())
}

/// A fact's value in the code font.
pub fn mono(text: impl Into<SharedString>, color: Hsla, t: &Tokens) -> Div {
    value(text, color).font_family(t.mono_font.clone())
}

/// A thin bar `width` wide filled to `fraction` (0 to 1) in `color`.
pub fn bar(width: f32, fraction: f64, color: Hsla, t: &Tokens) -> Div {
    let fill = (fraction.clamp(0., 1.) as f32 * width).round();
    div()
        .flex_none()
        .w(px(width))
        .h(px(5.))
        .rounded(px(3.))
        .bg(t.veil(0x14))
        .when(fill > 0., |this| this.child(div().w(px(fill)).h_full().rounded(px(3.)).bg(color)))
}

/// What kind of program a PE is: `Program · Windows GUI`.
pub fn kind_label(role: Option<&str>, subsystem: Option<&str>) -> Option<String> {
    let role = role.map(|role| match role {
        "application" => "Program".to_owned(),
        "dll" | "library" => "Library".to_owned(),
        "driver" => "Driver".to_owned(),
        other => sentence(other),
    });
    let subsystem = subsystem.map(|subsystem| match subsystem {
        "windows_cui" => "Windows console".to_owned(),
        "windows_gui" => "Windows GUI".to_owned(),
        "native" => "Native".to_owned(),
        "efi_application" => "EFI application".to_owned(),
        other => sentence(other),
    });
    match (role, subsystem) {
        (Some(role), Some(subsystem)) => Some(format!("{role} · {subsystem}")),
        (one, other) => one.or(other),
    }
}

fn sentence(identifier: &str) -> String {
    let words = identifier.replace('_', " ");
    let mut chars = words.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A SHA-256 as the design shortens it: `9f2c 07ab … 6e10 41d7`.
pub fn sha_label(sha: &str) -> String {
    if sha.len() < 16 || !sha.is_ascii() {
        return sha.to_owned();
    }
    let end = sha.len();
    format!("{} {} … {} {}", &sha[..4], &sha[4..8], &sha[end - 8..end - 4], &sha[end - 4..])
}

/// A PDB's identity as the design shortens it: `GUID 1c5a…e2f4 · age 1`.
pub fn identity_label(guid: &str, age: Option<u64>) -> String {
    let digits: String = guid.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_ascii_lowercase();
    let short = if digits.len() > 8 { format!("{}…{}", &digits[..4], &digits[digits.len() - 4..]) } else { digits };
    match age {
        Some(age) => format!("GUID {short} · age {age}"),
        None => format!("GUID {short}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_pe_says_what_kind_of_program_it_is() {
        assert_eq!(kind_label(Some("application"), Some("windows_gui")).as_deref(), Some("Program · Windows GUI"));
        assert_eq!(kind_label(Some("dll"), None).as_deref(), Some("Library"));
        assert_eq!(kind_label(None, Some("boot_application")).as_deref(), Some("Boot application"));
        assert_eq!(kind_label(None, None), None);
    }

    #[test]
    fn identities_are_shortened_at_both_ends() {
        assert_eq!(sha_label("9f2c07ab00000000000000000000000000000000000000000000000000006e1041d7"), "9f2c 07ab … 6e10 41d7");
        assert_eq!(sha_label("abc"), "abc");
        assert_eq!(identity_label("3A948121-747C-B385-E78F-A83B9DAE2A69", Some(1)), "GUID 3a94…2a69 · age 1");
    }
}
