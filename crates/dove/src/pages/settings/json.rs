//! "Edit settings.json": the same settings as the Settings page, as the
//! file they live in. It opens in the editor under a banner ("Same settings
//! as the Settings screen. Changes apply when you save." and Open the
//! Settings screen); the JSON server describes every option in place from
//! a schema made from the registry ([`schema`]), so typing a key offers
//! the ids with their kind, default and description. Saving the file (or a
//! project's `.dove/settings.json`) applies it (`store::file_saved`).

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    notification::{Notification, NotificationType},
};
use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::{
    settings::{
        registry::{self, Control, Def, Setting},
        store,
    },
    theme::{tokens, with_alpha},
    workspace::Workspace,
};

/// The kind a setting's value is, as JSON Schema says it.
fn kind(setting: &Setting) -> &'static str {
    match (setting.control, setting.default) {
        (Control::Toggle, _) | (_, Def::Bool(_)) => "boolean",
        (Control::Chips { .. }, _) | (_, Def::Strs(_)) => "array",
        (_, Def::Int(_)) => "integer",
        (_, Def::Float(_)) => "number",
        _ => "string",
    }
}

/// What the hint says after the id: "number · default 80", "ask · allow ·
/// never", "list".
pub fn hint(setting: &Setting) -> String {
    match setting.control {
        Control::Select(choices) | Control::Segmented(choices) => choices
            .iter()
            .map(|choice| match choice.value.value() {
                Value::String(text) => text,
                value => value.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" \u{b7} "),
        Control::Chips { .. } => "list".to_string(),
        _ => {
            let kind = match kind(setting) {
                "integer" => "number",
                "boolean" => "on or off",
                kind => kind,
            };
            format!("{kind} \u{b7} default {}", setting.default.value())
        }
    }
}

/// settings.json's schema: every setting of the registry, by id.
pub fn schema() -> Value {
    let mut properties = Map::new();
    for setting in registry::all().filter(|setting| setting.has_value()) {
        let page = setting.page.def().title;
        let mut words = format!("{}: {}.", hint(setting), setting.label);
        if !setting.description.is_empty() {
            words.push(' ');
            words.push_str(setting.description);
        }
        words.push_str(&format!(" Same as Settings \u{203a} {page} \u{203a} {}.", setting.label));
        if setting.project {
            words.push_str(" A project can set its own in .dove/settings.json.");
        }
        let mut property = json!({
            "description": words,
            "default": setting.default.value(),
        });
        match setting.control {
            Control::Select(choices) | Control::Segmented(choices) => {
                property["enum"] = Value::from(choices.iter().map(|choice| choice.value.value()).collect::<Vec<_>>());
                property["enumDescriptions"] = Value::from(
                    choices
                        .iter()
                        .map(|choice| {
                            if choice.description.is_empty() {
                                choice.label.to_string()
                            } else {
                                format!("{}: {}", choice.label, choice.description)
                            }
                        })
                        .collect::<Vec<_>>(),
                );
            }
            Control::Number { min, max, .. } => {
                property["type"] = Value::from(kind(setting));
                property["minimum"] = Value::from(min);
                property["maximum"] = Value::from(max);
            }
            Control::Chips { .. } => {
                property["type"] = Value::from("array");
                property["items"] = json!({ "type": "string" });
            }
            Control::Toggle | Control::Text { .. } => property["type"] = Value::from(kind(setting)),
            _ => {}
        }
        properties.insert(setting.id.to_string(), property);
    }
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": "dove settings (settings.json, .dove/settings.json)",
        "description": "The same settings as dove's Settings screen. Changes apply when you save.",
        "type": "object",
        "properties": properties,
    })
}

/// Hand the schema to the JSON server (before it starts).
pub fn provide_schema() {
    match serde_json::to_string_pretty(&schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("settings", text),
        Err(err) => log::warn!("could not write settings.json's schema: {err}"),
    }
}

/// Open the user's settings.json in the editor (made first when missing).
pub fn open(workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let path = store::user_file();
    if !path.exists() {
        let made = crate::settings::Settings::load().save();
        if let Err(err) = made {
            log::warn!("could not make {}: {err:#}", path.display());
        }
    }
    let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
}

/// Whether `path` is a settings file the Settings page reads.
pub fn is_settings_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "settings.json")
        && (path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove")
            || std::fs::canonicalize(path).ok() == std::fs::canonicalize(store::user_file()).ok())
}

/// The banner over a settings file in the editor.
pub fn banner(path: &Path, cx: &App) -> Option<AnyElement> {
    if !is_settings_file(path) {
        return None;
    }
    let t = tokens(cx);
    let project = path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove");
    // Saved with a mistake in it: the settings it held last stay.
    let error =
        if project { path.parent().and_then(Path::parent).and_then(store::project_error) } else { crate::settings::user_file_error() };
    let text: SharedString = match (&error, project) {
        (Some(why), _) => {
            format!("dove can't read this file ({why}). Until it's fixed, dove keeps the settings it had and saves no change to it.").into()
        }
        (None, true) => "This project's own settings, the same as the Settings screen's. Changes apply when you save.".into(),
        (None, false) => "Same settings as the Settings screen. Changes apply when you save.".into(),
    };
    let hue = if error.is_some() { t.warning } else { t.blue };
    Some(
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .w_full()
            .px(px(14.))
            .py(px(8.))
            .bg(with_alpha(hue, 0x14))
            .border_b_1()
            .border_color(t.veil(0x0f))
            .child(Icon::new(if error.is_some() { IconName::TriangleAlert } else { IconName::Settings }).size(px(19.)).text_color(hue))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(text))
            .child(
                div()
                    .id("open-settings-screen")
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenSettings), cx))
                    .child("Open the Settings screen"),
            )
            .into_any_element(),
    )
}

/// dove started with a settings.json it can't read (`why`): it says so in
/// the first window until dismissed, with Open settings.json.
pub fn unreadable_notice(why: String, window: &mut Window, cx: &mut App) {
    let notification = Notification::new()
        .with_type(NotificationType::Warning)
        .title("dove can't read settings.json")
        .message(format!("{why}. Until it's fixed, dove starts with the default settings and saves no change to the file."))
        .autohide(false)
        .content(|_, _, cx| {
            h_flex()
                .mt(px(8.))
                .child(Button::new("settings-unreadable-open").primary().small().label("Open settings.json").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        if let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.workspace.clone()) {
                            let file = store::user_file();
                            window.defer(cx, move |window, cx| {
                                let _ = workspace.update(cx, |workspace, cx| workspace.open_file(file, window, cx));
                            });
                        }
                        this.dismiss(window, cx);
                    },
                )))
                .into_any_element()
        });
    window.push_notification(notification, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::registry::{Choice, Page};
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn every_value_setting_is_described_in_the_schema() {
        let schema = schema();
        let properties = schema["properties"].as_object().unwrap();
        for setting in registry::all().filter(|setting| setting.has_value()) {
            let property = &properties[setting.id];
            assert_eq!(property["default"], setting.default.value(), "{}", setting.id);
            assert!(property["description"].as_str().unwrap().contains(setting.label), "{}", setting.id);
        }
        assert!(properties.keys().all(|id| registry::find(id).is_some()));
    }

    #[test]
    fn hints_say_the_kind_and_default_or_the_choices() {
        const CHOICES: &[Choice] =
            &[Choice::new(Def::Str("ask"), "Ask"), Choice::new(Def::Str("allow"), "Allow"), Choice::new(Def::Str("never"), "Never")];
        let select = Setting::new("a.b", Page::Agents, "", "", Def::Str("ask"), Control::Select(CHOICES));
        assert_eq!(hint(&select), "ask \u{b7} allow \u{b7} never");
        let number = Setting::new("a.c", Page::Agents, "", "", Def::Int(80), Control::Number { min: 0., max: 100., step: 5., unit: "%" });
        assert_eq!(hint(&number), "number \u{b7} default 80");
    }
}
