//! Appearance's own controls: the theme cards (with live preview and dual
//! dark/light system slots), accent swatches, code font list, and graphics line.

use std::sync::OnceLock;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    first_run::theme_choice::ThemeChoice,
    kit,
    settings::{
        registry::{Choice, Def},
        store::{self, RowCx},
    },
    theme::{self, Accent, Appearance, ThemeKey, ThemeMode, ThemePreview, ThemeSpec, tokens},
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
/// four, derived automatically from that theme's palette.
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

/// Settings › Appearance › Theme: built-in & user theme cards (with live
/// preview on hover), "Match the system", and dual dark/light auto-slots.
pub fn themes(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let sel = theme::selection(cx);
    let all_themes = theme::loaded_themes(cx);

    let dark_slot_spec = all_themes.iter().find(|s| s.key.id == sel.dark).or_else(|| all_themes.iter().find(|s| s.key.is_dark()));
    let light_slot_spec = all_themes.iter().find(|s| s.key.id == sel.light).or_else(|| all_themes.iter().find(|s| s.key.is_light()));

    let (system_dark, system_light) = match (dark_slot_spec, light_slot_spec) {
        (Some(d), Some(l)) => ThemePreview::system_halves(&d.palette, &l.palette),
        _ => ThemePreview::system_halves(dove_theme::default_dark_palette(), dove_theme::default_light_palette()),
    };

    let render_theme_card = |spec: &ThemeSpec| {
        let key: ThemeKey = spec.key.clone();
        let hover_key = key.clone();
        let click_id = key.id.clone();
        let label: SharedString = spec.name.clone().into();
        let picked = match sel.mode {
            ThemeMode::Dark => sel.dark == spec.key.id,
            ThemeMode::Light => sel.light == spec.key.id,
            ThemeMode::System => false,
        };
        let slot_badge: Option<&'static str> = if sel.mode == ThemeMode::System {
            if sel.dark == spec.key.id {
                Some("Dark slot")
            } else if sel.light == spec.key.id {
                Some("Light slot")
            } else {
                None
            }
        } else {
            None
        };
        let face = preview(ThemePreview::from_palette(&spec.palette));

        div()
            .id(SharedString::from(format!("theme-card-{}", spec.key.id)))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .w(px(150.))
            .cursor_pointer()
            .on_hover(move |hovered, _, cx| {
                if *hovered {
                    theme::set_preview(Some(hover_key.clone()), cx);
                } else {
                    theme::cancel_preview(cx);
                }
            })
            .on_click(move |_, _, cx| {
                if theme::selection(cx).mode == ThemeMode::System {
                    match key.appearance {
                        Appearance::Dark => theme::set_dark_slot(&click_id, cx),
                        Appearance::Light => theme::set_light_slot(&click_id, cx),
                    }
                } else {
                    theme::select_theme_by_id(&click_id, cx);
                }
            })
            .child(
                div()
                    .size_full()
                    .w(px(150.))
                    .h(px(96.))
                    .rounded(px(9.))
                    .overflow_hidden()
                    .child(face)
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(9.))
                            .when(picked || slot_badge.is_some(), |this| this.border_2().border_color(t.accent))
                            .when(!picked && slot_badge.is_none(), |this| this.border_1().border_color(t.border_default)),
                    )
                    .relative(),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.5))
                    .line_height(px(15.))
                    .when(picked || slot_badge.is_some(), |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                    .when(!picked && slot_badge.is_none(), |this| this.text_color(t.text_secondary))
                    .child(label)
                    .when_some(slot_badge, |this, badge| {
                        this.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(t.accent_tint)
                                .text_size(px(10.))
                                .text_color(t.accent)
                                .child(badge),
                        )
                    }),
            )
    };

    let system_picked = sel.mode == ThemeMode::System;
    let system_face = div().flex().size_full().child(div().w_1_2().h_full().bg(system_dark)).child(div().w_1_2().h_full().bg(system_light));
    let system_card = div()
        .id("theme-card-system")
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .w(px(150.))
        .cursor_pointer()
        .on_hover(|hovered, _, cx| {
            if *hovered {
                let reg = theme::registry_snapshot();
                let os_app = theme::appearance_from_window(cx.window_appearance());
                let mut preview_sel = theme::selection(cx);
                preview_sel.mode = ThemeMode::System;
                let key = reg.resolve(&preview_sel, os_app).key.clone();
                theme::set_preview(Some(key), cx);
            } else {
                theme::cancel_preview(cx);
            }
        })
        .on_click(|_, _, cx| theme::set_preference(ThemeChoice::System, cx))
        .child(
            div()
                .size_full()
                .w(px(150.))
                .h(px(96.))
                .rounded(px(9.))
                .overflow_hidden()
                .child(system_face)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(9.))
                        .when(system_picked, |this| this.border_2().border_color(t.accent))
                        .when(!system_picked, |this| this.border_1().border_color(t.border_default)),
                )
                .relative(),
        )
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(15.))
                .when(system_picked, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                .when(!system_picked, |this| this.text_color(t.text_secondary))
                .child("Match the system"),
        );

    let slot_note: SharedString = if system_picked {
        format!(
            "Following system: Dark uses {} · Light uses {}. Click any theme card above to assign its slot.",
            dark_slot_spec.map(|s| s.name.as_str()).unwrap_or("Dark"),
            light_slot_spec.map(|s| s.name.as_str()).unwrap_or("Light"),
        )
        .into()
    } else {
        format!(
            "Hover any theme to preview live. Custom JSONC themes in {} hot-reload automatically.",
            dove_theme::user_themes_dir().display()
        )
        .into()
    };

    let import_hover = t.surface_hover;
    let import_button = div()
        .id("appearance-import-theme")
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(26.))
        .px(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_default)
        .bg(t.surface_subtle)
        .text_size(px(12.))
        .text_color(t.text)
        .cursor_pointer()
        .hover(move |this| this.bg(import_hover))
        .child(Icon::new(IconName::Download).size(px(13.)).text_color(t.text_secondary))
        .child("Import VS Code / Zed theme…")
        .on_click(|_, window, cx| theme::prompt_import_theme(window, cx));

    div()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w_full()
        .pt(px(16.))
        .px(px(14.))
        .pb(px(14.))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(16.))
                .w_full()
                .child(system_card)
                .children(all_themes.iter().map(render_theme_card)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .w_full()
                .child(div().flex_1().min_w(px(200.)).text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(slot_note))
                .child(import_button),
        )
        .into_any_element()
}

/// Settings › Appearance › Accent colour: six swatches, the picked one
/// ringed with the theme's active knob ink.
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
                .bg(theme::accent_swatch(accent, t.dark))
                .cursor_pointer()
                .when(accent == current, |this| this.border_2().border_color(t.toggle_knob))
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
        (true, true) => "Not a graphics card: dove is drawn on the processor here, which is slow, so the lean look is on.",
        (true, false) => "Not a graphics card: dove is drawn on the processor here, which is slow. The lean look is off.",
    };
    kit::plain_row(graphics.adapter.clone(), Some(about.into()), None, &t).into_any_element()
}

/// Settings › Appearance › Window: subtle button to launch the in-app Component Preview.
pub fn component_preview_button(_: &RowCx, _: &mut Window, _cx: &mut App) -> AnyElement {
    kit::Btn::new("appearance-open-component-preview", "Open Preview")
        .outline()
        .icon(IconName::Shapes)
        .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenComponentPreview), cx))
        .into_any_element()
}
