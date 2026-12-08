//! Appearance's own controls: the three theme cards, the accent swatches,
//! the code font list and the graphics adapter's line.

use std::sync::OnceLock;

use gpui_kit::component::tooltip::{ManagedTooltipExt as _, Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    first_run::theme_choice::ThemeChoice,
    pages::settings::kit,
    settings::{
        registry::{Choice, Def},
        store::{self, RowCx},
    },
    theme::{Accent, ThemeId, ThemePreview, tokens},
};

/// Monospaced families dove offers when they are installed, beside the
/// bundled JetBrains Mono; any other installed family named "… Mono" or
/// "… Code" is offered too.
const KNOWN_MONO: &[&str] = &[
    "Cascadia Code",
    "Cascadia Mono",
    "Consolas",
    "Fira Code",
    "Fira Mono",
    "Source Code Pro",
    "Hack",
    "Iosevka",
    "Inconsolata",
    "Menlo",
    "Monaco",
    "SF Mono",
    "Courier New",
    "Lucida Console",
    "Victor Mono",
];

/// The monospaced families installed here, JetBrains Mono first.
pub(crate) fn mono_families(cx: &App) -> Vec<String> {
    let mut names = vec![crate::theme::MONO_FONT.to_string()];
    let mut installed = cx.text_system().all_font_names();
    installed.sort();
    installed.dedup();
    for name in installed {
        let known = KNOWN_MONO.contains(&name.as_str());
        let named = (name.ends_with(" Mono") || name.ends_with(" Code")) && !name.contains("Emoji");
        if (known || named) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The installed code fonts, found once (the list doesn't change while dove
/// runs); the choices borrow their names from here.
static MONO_NAMES: OnceLock<Vec<String>> = OnceLock::new();

fn mono_names(cx: &App) -> &'static [String] {
    MONO_NAMES.get_or_init(|| mono_families(cx))
}

/// The code fonts installed here.
pub(crate) fn code_font_choices(cx: &App) -> &'static [Choice] {
    static CHOICES: OnceLock<Vec<Choice>> = OnceLock::new();
    CHOICES.get_or_init(|| mono_names(cx).iter().map(|name| Choice::new(Def::Str(name), name)).collect())
}

/// A select over runtime `choices`, writing the row's scope.
pub(crate) fn dynamic_select(row: &RowCx, choices: &'static [Choice], cx: &App) -> AnyElement {
    let t = tokens(cx);
    let setting = row.setting;
    let scope = row.scope.clone();
    kit::select(
        format!("{}-list", setting.id),
        choices,
        &row.value,
        None,
        &t,
        cx,
        std::rc::Rc::new(move |value: Value, _, _, cx: &mut App| store::set(setting.id, &scope, Some(value), cx)),
    )
}

/// Settings › Appearance › Code font.
pub fn code_font(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    dynamic_select(row, code_font_choices(cx), cx)
}

/// Settings › Appearance › Accessibility › Code text size: Text's own
/// setting (it is registered once), its stepper here too.
pub fn code_size(row: &RowCx, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(setting) = crate::settings::registry::find("appearance.code_size") else {
        return div().into_any_element();
    };
    let value = store::shown(setting.id, &row.scope);
    let scope_key = match &row.scope {
        store::Scope::User => "user".to_string(),
        store::Scope::Project(root) => root.to_string_lossy().to_string(),
    };
    let key: SharedString = format!("{}@{scope_key}@accessibility", setting.id).into();
    let field = kit::stepper_field(ElementId::Name(format!("stepper-field-{key}").into()), setting, row.scope.clone(), window, cx);
    kit::stepper(key, &field, &value, setting, row.scope.clone(), window, cx).0
}

/// One theme's little window: a side bar of three lines and a code area of
/// four, in that theme's own colours.
fn preview(theme: ThemePreview) -> Div {
    let bar = |width: f32, color: Hsla| div().w(px(width)).h(px(4.)).rounded(px(2.)).bg(color);
    div()
        .flex()
        .size_full()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .w(px(40.))
                .h_full()
                .pt(px(10.))
                .pl(px(8.))
                .bg(theme.side)
                .child(bar(22., theme.side_line))
                .child(bar(18., theme.side_line))
                .child(bar(24., theme.accent)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .flex_1()
                .h_full()
                .pt(px(10.))
                .pl(px(8.))
                .bg(theme.code)
                .child(bar(60., theme.keyword))
                .child(bar(78., theme.code_line))
                .child(bar(44., theme.function))
                .child(bar(70., theme.code_line)),
        )
}

/// Settings › Appearance › Theme: Dark, Light and Match the system as
/// cards (the design's "themes" cell).
pub fn themes(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let current = crate::theme::preference(cx);
    let (system_dark, system_light) = ThemeId::system_preview();
    let card = |choice: ThemeChoice, label: &'static str, face: Div| {
        let picked = choice == current;
        div()
            .id(label)
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .w(px(150.))
            .cursor_pointer()
            .on_click(move |_, _, cx| crate::theme::set_preference(choice, cx))
            .child(
                div()
                    .size_full()
                    .w(px(150.))
                    .h(px(96.))
                    .rounded(px(9.))
                    .overflow_hidden()
                    .child(face)
                    .child(
                        // The ring sits over the picture, inside its edge.
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(9.))
                            .when(picked, |this| this.border_2().border_color(t.blue))
                            .when(!picked, |this| this.border_1().border_color(t.veil(0x1f))),
                    )
                    .relative(),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .when(picked, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!picked, |this| this.text_color(t.text_secondary))
                    .child(label),
            )
    };
    let system = div()
        .flex()
        .size_full()
        .child(div().w_1_2().h_full().bg(system_dark))
        .child(div().w_1_2().h_full().bg(system_light));
    div()
        .flex()
        .items_center()
        .gap(px(18.))
        .w_full()
        .pt(px(16.))
        .px(px(14.))
        .pb(px(14.))
        .child(card(ThemeChoice::Dark, "Dark", preview(ThemeId::Dark.preview())))
        .child(card(ThemeChoice::Light, "Light", preview(ThemeId::Light.preview())))
        .child(card(ThemeChoice::System, "Match the system", system))
        .into_any_element()
}

/// Settings › Appearance › Accent colour: six swatches, the picked one
/// ringed in white.
pub fn accents(row: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let current = Accent::from_id(row.value.as_str().unwrap_or_default());
    let setting = row.setting;
    let scope = row.scope.clone();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .children(Accent::ALL.into_iter().map(|accent| {
            let scope = scope.clone();
            div()
                .id(accent.id())
                .size(px(18.))
                .rounded(px(9.))
                .bg(accent.swatch(t.dark))
                .cursor_pointer()
                .when(accent == current, |this| this.border_2().border_color(gpui_kit::white()))
                .managed_tooltip(move |window, cx| Tooltip::new(accent.label()).build(window, cx))
                .on_click(move |_, _, cx| store::set(setting.id, &scope, Some(Value::from(accent.id())), cx))
        }))
        .into_any_element()
}

/// Settings › Appearance › Graphics: the adapter that draws dove, and what
/// that means for the lean look.
pub fn graphics(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let Some(graphics) = crate::lean::graphics(cx).cloned() else {
        return div().into_any_element();
    };
    let about: &'static str = match (graphics.software, crate::lean::is_on(cx)) {
        (false, _) => "The graphics card that draws dove.",
        (true, true) => "Not a graphics card: Windows draws dove on the processor here, which is slow, so the lean look is on.",
        (true, false) => "Not a graphics card: Windows draws dove on the processor here, which is slow. The lean look is off.",
    };
    kit::plain_row(graphics.adapter.clone(), Some(about.into()), None, &t).into_any_element()
}
