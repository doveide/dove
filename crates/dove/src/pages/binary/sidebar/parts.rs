//! Pieces the sidebar's tabs share, at the design's sizes ("Sidebar ·
//! Binary"): the status line under the picker, the filter field with its
//! regex toggle, the segmented kinds, a list's header, list rows, tags,
//! the footnote under a list, and the notices for the engine's state
//! (preparing, partial, failed).

use std::{collections::HashMap, hash::Hash};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Control as _, spinner},
    theme::{Tokens, with_alpha},
};

/// A filter field's text for each list it filters (a binary's, a
/// binary's search mode's): the field shows the text of the list shown, so
/// switching binaries never carries one binary's filter to another.
pub(crate) struct FilterMemory<K> {
    texts: HashMap<K, String>,
    shown: Option<K>,
}

impl<K: Eq + Hash + Clone> FilterMemory<K> {
    pub fn new() -> FilterMemory<K> {
        FilterMemory { texts: HashMap::new(), shown: None }
    }

    /// Show `to`'s list: `current`, the field's text, is kept for the list
    /// shown until now. The text for the field when `to` is another list.
    pub fn switch(&mut self, current: &str, to: K) -> Option<String> {
        if self.shown.as_ref() == Some(&to) {
            return None;
        }
        if let Some(shown) = self.shown.take() {
            if current.is_empty() {
                self.texts.remove(&shown);
            } else {
                self.texts.insert(shown, current.to_owned());
            }
        }
        let text = self.texts.get(&to).cloned().unwrap_or_default();
        self.shown = Some(to);
        Some(text)
    }

    /// Forget the lists `gone` picks (a closed binary's).
    pub fn forget(&mut self, gone: impl Fn(&K) -> bool) {
        self.texts.retain(|key, _| !gone(key));
        if self.shown.as_ref().is_some_and(&gone) {
            self.shown = None;
        }
    }
}

/// Show `to`'s filter in `input` (see [`FilterMemory::switch`]); whether
/// the field's text was replaced.
pub(crate) fn show_filter<K: Eq + Hash + Clone>(
    memory: &mut FilterMemory<K>,
    input: &Entity<InputState>,
    to: K,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let current = input.read(cx).value().to_string();
    match memory.switch(&current, to) {
        Some(text) => {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
            true
        }
        None => false,
    }
}

/// The gap between list rows.
pub(crate) const ROW_GAP: f32 = 1.;

/// Rows from the end of what is loaded at which the next page is asked for.
pub(crate) const PREFETCH_ROWS: usize = 64;

/// The line under the picker ("522 functions · all decompiled in 0.6 s"):
/// an icon, then muted text.
pub(crate) fn status_line(icon: Option<AnyElement>, text: impl Into<SharedString>, t: &Tokens) -> Div {
    h_flex().flex_none().w_full().pt(px(7.)).pb(px(6.)).px(px(14.)).gap(px(6.)).children(icon).child(
        div().flex_shrink(1.).min_w_0().truncate().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).child(text.into()),
    )
}

/// A status line's icon in `color`.
pub(crate) fn status_icon(icon: IconName, size: f32, color: Hsla) -> AnyElement {
    Icon::new(icon).flex_none().size(px(size)).text_color(color).into_any_element()
}

/// The filter field: a magnifier, the input, then `trailing` (the regex
/// toggle, or Known ⌄). Its ring turns blue while it has the keys.
pub(crate) fn filter_field(input: &Entity<InputState>, focused: bool, trailing: Option<AnyElement>, t: &Tokens) -> Div {
    div().flex_none().w_full().pt(px(2.)).pb(px(6.)).px(px(10.)).child(
        h_flex()
            .h(px(26.))
            .pl(px(8.))
            .pr(px(6.))
            .gap(px(7.))
            .rounded(px(6.))
            .bg(t.shade(0x38))
            .border_1()
            .border_color(if focused { with_alpha(t.blue, 0x99) } else { t.veil(0x12) })
            .child(Icon::new(IconName::Search).flex_none().size(px(12.)).text_color(if focused { t.text_secondary } else { t.text_faint }))
            .child(div().flex_1().min_w_0().child(Input::new(input).small().appearance(false).cleanable(false).px_0().text_size(px(12.))))
            .children(trailing),
    )
}

/// The field's `.*` toggle: matches the filter as a regular expression
/// while on.
pub(crate) fn regex_toggle(
    id: impl Into<ElementId>,
    on: bool,
    t: &Tokens,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .control(accesskit::Role::CheckBox, "Regular expression", t)
        .aria_selected(on)
        .cursor_pointer()
        .child(Icon::new(IconName::Regex).size(px(13.)).text_color(if on { t.blue } else { t.text_faint }))
        .managed_tooltip(|window, cx| Tooltip::new("Regular expression").build(window, cx))
        .on_click(click)
        .into_any_element()
}

/// The design's segmented kinds ("All · UTF-16 · ASCII · Used", "Text ·
/// Bytes · Instructions · Constants", "Types · Classes"): a 22px pill
/// with an 18px segment per label, the chosen one filled.
pub(crate) fn segments<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: &[(T, SharedString)],
    chosen: T,
    t: &Tokens,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let choose = std::rc::Rc::new(choose);
    h_flex().id(id).flex_none().role(accesskit::Role::TabList).h(px(22.)).p(px(2.)).gap(px(2.)).rounded(px(6.)).bg(t.veil(0x0d)).children(
        options.iter().enumerate().map(|(ix, (value, label))| {
            let selected = *value == chosen;
            let (value, choose) = (*value, choose.clone());
            div()
                .id((id, ix))
                .control(accesskit::Role::Tab, label.clone(), t)
                .aria_selected(selected)
                .flex_none()
                .h(px(18.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(11.5))
                .line_height(px(14.))
                .when(selected, |this| this.bg(t.veil(0x1c)).font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!selected, |this| this.text_color(t.text_secondary).hover(|this| this.bg(t.veil(0x0a))))
                .child(label.clone())
                .on_click(move |_, window, cx| choose(value, window, cx))
        }),
    )
}

/// A list's header (24px): `left` (caps, a ⌄ menu, a count), then `right`
/// caps at the end.
pub(crate) fn list_header(left: AnyElement, right: Option<&'static str>, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .w_full()
        .h(px(24.))
        .px(px(14.))
        .gap(px(5.))
        .child(left)
        .child(div().flex_1())
        .children(right.map(|right| caps(right, t)))
}

/// The header's menu: caps, a ⌄ and a faint count.
pub(crate) fn header_menu(label: impl Into<SharedString>, count: Option<String>, t: &Tokens) -> Stateful<Div> {
    let label = label.into();
    h_flex()
        .id(SharedString::from(format!("binary-list-menu-{label}")))
        .control(accesskit::Role::Button, label.clone(), t)
        .gap(px(5.))
        .cursor_pointer()
        .child(caps(label, t))
        .child(Icon::new(IconName::ChevronDown).flex_none().size(px(10.)).text_color(t.text_muted))
        .children(count.map(|count| div().flex_none().text_size(px(10.5)).line_height(px(13.)).text_color(t.text_faint).child(count)))
}

/// A filtered list's header: "1 match", "5 matches".
pub(crate) fn matches(count: usize) -> String {
    match count {
        1 => "1 match".to_owned(),
        count => format!("{} matches", crate::panes::sidebar::parts::thousands(count)),
    }
}

/// Small capitals in muted ink: a column's or a section's name.
pub(crate) fn caps(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .text_size(px(10.5))
        .line_height(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.text_muted)
        .child(text.into().to_uppercase())
}

/// A list: rows 6px in from the sidebar's edges.
pub(crate) fn list_body() -> Div {
    div().flex_1().min_h_0().w_full().px(px(6.))
}

/// A list row: 24px, the design's 8px padding plus `indent`, filled blue
/// when `selected`.
pub(crate) fn row_frame(id: impl Into<ElementId>, indent: f32, selected: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(24.))
        .pl(px(8. + indent))
        .pr(px(8.))
        .gap(px(7.))
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(with_alpha(t.blue, 0x24)))
        .when(!selected, |this| this.hover(|this| this.bg(t.veil(0x0a))))
}

/// A row's main text, truncated: 12.5px, medium when selected.
pub(crate) fn name_cell(text: impl Into<SharedString>, color: Hsla, selected: bool) -> Div {
    div()
        .flex_shrink(1.)
        .min_w_0()
        .truncate()
        .text_size(px(12.5))
        .line_height(px(15.))
        .text_color(color)
        .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
        .child(text.into())
}

/// A row's text in the mono font (a string, a class, an address name).
pub(crate) fn mono_cell(text: impl Into<SharedString>, color: Hsla, selected: bool, t: &Tokens) -> Div {
    div()
        .flex_shrink(1.)
        .min_w_0()
        .truncate()
        .font_family(t.mono_font.clone())
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(color)
        .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
        .child(text.into())
}

/// An address at a row's end: mono 11px, without `0x` (the design's
/// `14000ca10`), lighter on the selected row.
pub(crate) fn address_cell(address: u64, selected: bool, t: &Tokens) -> Div {
    div()
        .flex_none()
        .font_family(t.mono_font.clone())
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(if selected { t.text_secondary } else { t.text_faint })
        .child(format!("{address:x}"))
}

/// A short faint fact at a row's end ("536 B", "4,210 classes", "IM4P").
pub(crate) fn detail_cell(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().flex_none().text_size(px(11.)).line_height(px(13.)).text_color(t.text_faint).whitespace_nowrap().child(text.into())
}

/// A muted count at a row's end ("2" users, "3" hits).
pub(crate) fn count_cell(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().flex_none().text_size(px(11.5)).line_height(px(14.)).text_color(t.text_muted).whitespace_nowrap().child(text.into())
}

/// A tag after a row's name ("UTF-16", "export").
pub(crate) fn tag(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .h(px(13.))
        .px(px(5.))
        .flex()
        .items_center()
        .rounded(px(4.))
        .bg(t.veil(0x12))
        .text_size(px(10.5))
        .line_height(px(13.))
        .text_color(t.text_muted)
        .whitespace_nowrap()
        .child(text.into())
}

/// The faint note under a list (where its rows come from), `top` below it.
pub(crate) fn footnote(text: impl Into<SharedString>, top: f32, t: &Tokens) -> Div {
    div().flex_none().w_full().pt(px(top)).px(px(14.)).text_size(px(11.)).line_height(px(16.)).text_color(t.text_faint).child(text.into())
}

/// What a notice says about the engine's answer.
pub(crate) enum Notice {
    /// An index is being built; the list fills when it is ready.
    Preparing(String),
    /// The answer is partial: why, one line per source.
    Partial(Vec<String>),
    /// No answer: the engine's message.
    Failed(String),
}

/// A notice above a list. A partial answer shows its first reason; the
/// rest are in the tooltip.
pub(crate) fn notice(id: impl Into<ElementId>, notice: Notice, t: &Tokens) -> Stateful<Div> {
    let (icon, color, text, tooltip): (AnyElement, Hsla, String, Option<String>) = match notice {
        Notice::Preparing(text) => (spinner(12., t.text_muted).into_any_element(), t.text_secondary, text, None),
        Notice::Partial(reasons) => {
            let first = reasons.first().cloned().unwrap_or_default();
            let more = reasons.len().saturating_sub(1);
            let text = if more > 0 { format!("Partial: {first} (+{more} more)") } else { format!("Partial: {first}") };
            (
                Icon::new(IconName::Info).size(px(12.)).text_color(t.text_muted).into_any_element(),
                t.text_muted,
                text,
                Some(reasons.join("\n")),
            )
        }
        Notice::Failed(message) => {
            (Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(), t.red, message, None)
        }
    };
    div()
        .id(id)
        .flex_none()
        .mx(px(10.))
        .mb(px(6.))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(6.))
        .bg(t.veil(0x08))
        .flex()
        .items_start()
        .gap(px(6.))
        .child(div().flex_none().pt(px(2.)).child(icon))
        .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(16.)).text_color(color).child(text))
        .when_some(tooltip, |this, tooltip| this.managed_tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)))
}

/// Whether a list showing rows up to `last_visible` of `loaded` should ask
/// for more.
pub(crate) fn wants_more(last_visible: usize, loaded: usize) -> bool {
    last_visible + PREFETCH_ROWS >= loaded
}

/// A filter as typed: a case-blind substring, or a regular expression
/// while the `.*` toggle is on (an invalid one matches nothing and says
/// why).
pub(crate) enum Needle {
    Text(String),
    Regex(regex::Regex),
    Invalid(String),
}

impl Needle {
    pub fn new(typed: &str, regex: bool) -> Needle {
        let typed = typed.trim();
        if !regex {
            return Needle::Text(typed.to_lowercase());
        }
        match regex::RegexBuilder::new(typed).case_insensitive(true).size_limit(1 << 20).build() {
            Ok(regex) => Needle::Regex(regex),
            Err(error) => Needle::Invalid(error.to_string().lines().last().unwrap_or_default().trim().to_owned()),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Needle::Text(text) if text.is_empty())
    }

    /// Whether any of `texts` matches.
    pub fn matches<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> bool {
        match self {
            Needle::Text(needle) => needle.is_empty() || texts.into_iter().any(|text| text.to_lowercase().contains(needle.as_str())),
            Needle::Regex(regex) => texts.into_iter().any(|text| regex.is_match(text)),
            Needle::Invalid(_) => false,
        }
    }

    /// What the filter is, to tell when it changed.
    pub fn key(&self) -> String {
        match self {
            Needle::Text(text) => format!("t:{text}"),
            Needle::Regex(regex) => format!("r:{}", regex.as_str()),
            Needle::Invalid(_) => "invalid".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn each_binary_keeps_its_own_filter() {
        let mut memory = FilterMemory::new();
        assert_eq!(memory.switch("", 1).as_deref(), Some(""));
        // The user filters binary 1, then opens binary 2: its field is empty.
        assert_eq!(memory.switch("CreateFile", 2).as_deref(), Some(""));
        assert_eq!(memory.switch("main", 1).as_deref(), Some("CreateFile"));
        assert_eq!(memory.switch("CreateFile", 1), None, "the same list keeps the field as it is");
        assert_eq!(memory.switch("CreateFile", 2).as_deref(), Some("main"));
        memory.forget(|key| *key == 1);
        assert_eq!(memory.switch("", 1).as_deref(), Some(""), "a closed binary's filter is gone");
    }

    #[test]
    fn more_rows_are_asked_for_near_the_end() {
        assert!(!wants_more(100, 256));
        assert!(wants_more(192, 256));
        assert!(wants_more(0, 10));
    }

    #[test]
    fn a_filter_is_text_or_a_regular_expression() {
        let text = Needle::new(" Encoding ", false);
        assert!(text.matches(["detect_encoding"]));
        assert!(!text.matches(["sub_140001000"]));
        assert!(Needle::new("", false).is_empty());
        let regex = Needle::new("^sub_1400(0|1)", true);
        assert!(regex.matches(["sub_140001000"]));
        assert!(!regex.matches(["sub_140021000", "detect_encoding"]));
        // Typed by a regex user, `.` still matches any character.
        assert!(Needle::new("detect.encoding", true).matches(["detect_encoding"]));
        let invalid = Needle::new("(unclosed", true);
        assert!(matches!(invalid, Needle::Invalid(_)));
        assert!(!invalid.matches(["(unclosed"]));
    }
}
