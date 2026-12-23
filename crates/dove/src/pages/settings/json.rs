//! "Edit settings.jsonc": the same settings as the Settings page, as the
//! JSONC file they live in. Opens in the editor under a banner ("Same settings
//! as the Settings screen. Changes apply when you save." and Open the
//! Settings screen); the JSON server describes every option in place from live
//! Draft 2019-09 schemas ([`user_schema`], [`project_schema`]), including
//! dynamic enums (themes, languages), `Def::Null` structured settings, OS
//! overrides, and `[language]` overrides. Saving or editing externally applies
//! automatically via the global file watcher (`store::start_watcher`).

use std::path::Path;

use dove_config::{DynamicEnums, SchemaTarget, paths};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, WindowExt as _, h_flex,
    notification::{Notification, NotificationType},
};
use gpui_kit::*;
use serde_json::Value;

use crate::{
    settings::{
        registry::{Control, Def, Setting},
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

fn dynamic_enums() -> DynamicEnums {
    let languages = dove_lsp::registry::registry().languages.iter().map(|lang| lang.id.clone()).collect();
    let themes = crate::theme::registry_snapshot().theme_ids();
    DynamicEnums { themes, fonts: vec!["JetBrains Mono".into(), "Inter".into()], languages, actions: crate::commands::command_ids() }
}

/// Complete Draft 2019-09 JSON Schema for user `settings.jsonc` / `settings.json`.
pub fn schema() -> Value {
    dove_config::schema::generate_schema(&store::all_schema_entries(), SchemaTarget::User, &dynamic_enums())
}

/// Complete Draft 2019-09 JSON Schema for project `.dove/settings.jsonc` /
/// `.dove/settings.json` (project-allowed settings only).
pub fn project_schema() -> Value {
    dove_config::schema::generate_schema(&store::all_schema_entries(), SchemaTarget::Project, &dynamic_enums())
}

/// Complete Draft 2019-09 JSON Schema for user `keymap.jsonc` / `keymap.json`,
/// including live autocomplete for all registered Dove commands and focus contexts.
pub fn keymap_schema() -> Value {
    dove_commands::generate_keymap_schema(crate::commands::registry())
}

/// Complete Draft 2019-09 JSON Schema for user `tasks.jsonc` and project
/// `.dove/tasks.jsonc`.
pub fn tasks_schema() -> Value {
    dove_tasks::generate_tasks_schema()
}

/// Hand the user (`dove:settings`), project (`dove:project-settings`), custom
/// theme (`dove:theme`), keymap (`dove:keymap`), and tasks (`dove:tasks`)
/// Draft 2019-09 schemas to
/// the JSON server (before it starts).
pub fn provide_schema() {
    match serde_json::to_string_pretty(&schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("settings", text),
        Err(err) => log::warn!("could not write settings schema: {err}"),
    }
    match serde_json::to_string_pretty(&project_schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("project-settings", text),
        Err(err) => log::warn!("could not write project-settings schema: {err}"),
    }
    match serde_json::to_string_pretty(&dove_theme::theme_schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("theme", text),
        Err(err) => log::warn!("could not write theme schema: {err}"),
    }
    match serde_json::to_string_pretty(&keymap_schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("keymap", text),
        Err(err) => log::warn!("could not write keymap schema: {err}"),
    }
    match serde_json::to_string_pretty(&tasks_schema()) {
        Ok(text) => dove_lsp::registry::provide_schema("tasks", text),
        Err(err) => log::warn!("could not write tasks schema: {err}"),
    }
}

/// Open the user's `settings.jsonc` (or existing `settings.json`) in the
/// editor, creating a sparse starter file when missing.
pub fn open(workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let path = store::user_file();
    if let Err(err) = store::ensure_user_file() {
        log::warn!("could not make {}: {err:#}", path.display());
    }
    let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
}

/// Open the user's standalone `keymap.jsonc` (or existing `keymap.json`) in
/// the editor, creating the starter template when missing.
pub fn open_keymap(workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let path = match crate::first_run::keymap::ensure_user_keymap_file() {
        Ok(path) => path,
        Err(err) => {
            let fallback = crate::first_run::keymap::user_keymap_path();
            log::warn!("could not make {}: {err:#}", fallback.display());
            fallback
        }
    };
    let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
}

/// Whether `path` is a settings file the Settings page reads (`settings.jsonc`
/// or `settings.json`, user or `.dove/`).
pub fn is_settings_file(path: &Path) -> bool {
    path.file_name().is_some_and(paths::is_settings_filename)
        && (path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove")
            || std::fs::canonicalize(path).ok() == std::fs::canonicalize(store::user_file()).ok())
}

/// Whether `path` is the user's standalone keymap file (`keymap.jsonc` or
/// `keymap.json` in `<config>/dove`).
pub fn is_keymap_file(path: &Path) -> bool {
    if !path.file_name().is_some_and(dove_commands::is_keymap_filename) {
        return false;
    }
    let user = crate::first_run::keymap::user_keymap_path();
    if path == user {
        return true;
    }
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(path), std::fs::canonicalize(&user)) {
        return a == b;
    }
    path.parent() == user.parent()
}

/// Whether `path` is a Dove declarative tasks file (`<config>/dove/tasks.jsonc`
/// / `tasks.json` or `<project>/.dove/tasks.jsonc` / `.dove/tasks.json`).
pub fn is_tasks_file(path: &Path) -> bool {
    if !path.file_name().is_some_and(dove_tasks::is_tasks_filename) {
        return false;
    }
    if path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove") {
        return true;
    }
    let user = crate::task_runner::user_tasks_path();
    if path == user {
        return true;
    }
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(path), std::fs::canonicalize(&user)) {
        return a == b;
    }
    path.parent() == user.parent()
}

/// The banner over `settings.jsonc`, `keymap.jsonc`, or `tasks.jsonc` in the editor.
pub fn banner(path: &Path, cx: &App) -> Option<AnyElement> {
    if is_keymap_file(path) {
        return Some(keymap_banner(cx));
    }
    if is_tasks_file(path) {
        return Some(tasks_banner(path, cx));
    }
    if !is_settings_file(path) {
        return None;
    }
    let t = tokens(cx);
    let project = path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove");
    let error =
        if project { path.parent().and_then(Path::parent).and_then(store::project_error) } else { crate::settings::user_file_error() };
    let diags = if project {
        path.parent().and_then(Path::parent).map(store::project_diagnostics).unwrap_or_default()
    } else {
        store::user_diagnostics()
    };
    let has_warning = error.is_some() || !diags.is_empty();
    let text: SharedString = match (&error, diags.as_slice(), project) {
        (Some(why), _, _) => {
            format!("dove can't read this file ({why}). Until it's fixed, dove keeps the settings it had and saves no change to it.").into()
        }
        (None, [first, rest @ ..], _) => {
            let suffix = if rest.is_empty() { String::new() } else { format!(" (+{} more)", rest.len()) };
            format!("Ignoring invalid setting: {}{suffix}. Other settings still apply.", first.summary()).into()
        }
        (None, [], true) => "This project's own settings (comments & trailing commas supported). Changes apply automatically.".into(),
        (None, [], false) => {
            "Same settings as the Settings screen (comments & trailing commas supported). Changes apply automatically.".into()
        }
    };
    let hue = if has_warning { t.warning } else { t.blue };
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
            .border_color(t.border_subtle)
            .child(Icon::new(if has_warning { IconName::TriangleAlert } else { IconName::Settings }).size(px(19.)).text_color(hue))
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

/// The banner shown over `keymap.jsonc` / `keymap.json` in a file pane.
fn keymap_banner(cx: &App) -> AnyElement {
    let t = tokens(cx);
    let error = crate::first_run::keymap::user_keymap_error();
    let diags = crate::first_run::keymap::user_keymap_diagnostics();
    let has_warning = error.is_some() || !diags.is_empty();
    let text: SharedString = match (&error, diags.as_slice()) {
        (Some(why), _) => format!("dove can't read this keymap ({why}). Until it's fixed, dove keeps the shortcuts it had.").into(),
        (None, [first, rest @ ..]) => {
            let suffix = if rest.is_empty() { String::new() } else { format!(" (+{} more)", rest.len()) };
            format!("Ignoring invalid binding: {}{suffix}. Other shortcuts still apply.", first.summary()).into()
        }
        (None, []) => {
            "Same shortcuts as Settings › Keyboard shortcuts (comments & trailing commas supported). Changes apply automatically.".into()
        }
    };
    let hue = if has_warning { t.warning } else { t.blue };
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
        .border_color(t.border_subtle)
        .child(Icon::new(if has_warning { IconName::TriangleAlert } else { IconName::Keyboard }).size(px(19.)).text_color(hue))
        .child(div().flex_1().min_w_0().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(text))
        .child(
            div()
                .id("open-keyboard-shortcuts")
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(t.blue)
                .cursor_pointer()
                .hover(|this| this.underline())
                .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::OpenKeyboardShortcuts), cx))
                .child("Open Keyboard shortcuts"),
        )
        .into_any_element()
}

/// The banner shown over `tasks.jsonc` / `.dove/tasks.jsonc` in a file pane.
fn tasks_banner(path: &Path, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let project = path.parent().and_then(Path::file_name).is_some_and(|dir| dir == ".dove");
    let error = if project {
        path.parent().and_then(Path::parent).and_then(crate::task_runner::project_error)
    } else {
        crate::task_runner::user_error()
    };
    let diags = if project {
        path.parent().and_then(Path::parent).map(crate::task_runner::project_diagnostics).unwrap_or_default()
    } else {
        crate::task_runner::user_diagnostics()
    };
    let has_warning = error.is_some() || !diags.is_empty();
    let text: SharedString = match (&error, diags.as_slice(), project) {
        (Some(why), _, _) => {
            format!("dove can't read this tasks file ({why}). Until it's fixed, dove keeps the tasks it had.").into()
        }
        (None, [first, rest @ ..], _) => {
            let suffix = if rest.is_empty() { String::new() } else { format!(" (+{} more)", rest.len()) };
            format!("Ignoring invalid task: {}{suffix}. Other tasks still apply.", first.summary()).into()
        }
        (None, [], true) => {
            "Project tasks (.dove/tasks.jsonc) — comments & trailing commas supported. Changes apply automatically; untrusted projects prompt before running.".into()
        }
        (None, [], false) => {
            "Declarative tasks (comments & trailing commas supported). Changes apply automatically — run from Ctrl+K (#) or bind task::Spawn in keymap.jsonc.".into()
        }
    };
    let hue = if has_warning { t.warning } else { t.blue };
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
        .border_color(t.border_subtle)
        .child(Icon::new(if has_warning { IconName::TriangleAlert } else { IconName::SquareTerminal }).size(px(19.)).text_color(hue))
        .child(div().flex_1().min_w_0().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(text))
        .into_any_element()
}

/// dove started with a settings file it can't read (`why`): it says so in
/// the first window until dismissed, with an Open button.
pub fn unreadable_notice(why: String, window: &mut Window, cx: &mut App) {
    let filename = store::user_file().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "settings.jsonc".to_owned());
    let notification = Notification::new()
        .with_type(NotificationType::Warning)
        .title(format!("dove can't read {filename}"))
        .message(format!("{why}. Until it's fixed, dove starts with the default settings and saves no change to the file."))
        .autohide(false)
        .content(move |_, _, cx| {
            let label = format!("Open {filename}");
            h_flex()
                .mt(px(8.))
                .child(crate::kit::Btn::new("settings-unreadable-open", label).primary().small().on_click(cx.listener(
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
    use crate::settings::registry::{self, Choice, Page};
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn every_value_setting_is_described_in_the_schema() {
        let user_schema = schema();
        assert_eq!(user_schema["$schema"], "https://json-schema.org/draft/2019-09/schema");
        let properties = user_schema["properties"].as_object().unwrap();
        for setting in registry::all().filter(|setting| setting.has_value()) {
            let property = &properties[setting.id];
            assert_eq!(property["default"], setting.default.value(), "{}", setting.id);
            assert!(property["description"].as_str().unwrap().contains(setting.label), "{}", setting.id);
        }
        // Structured Def::Null settings and schema_version are also present.
        assert!(properties.contains_key("schema_version"));
        assert!(properties.contains_key("terminal.shell"));
        assert!(properties.contains_key("editor.language_servers"));
        assert!(properties.contains_key("appearance.code_layout"));
        assert!(properties.contains_key("desktop_dock.settings"));
        assert!(properties.contains_key("keyboard.bindings"));
        assert!(properties.contains_key("vim"));
        assert!(properties.contains_key("vim_mode"));
        assert!(properties.contains_key("vim.enabled"));
        assert!(properties.contains_key("vim.leader"));
        assert!(properties.contains_key("vim.timeout_ms"));
        assert!(properties.contains_key("vim.map"));
        // Fonts offer suggestions without a restrictive enum.
        assert!(properties["appearance.code_font"].get("enum").is_none());
        assert!(properties["terminal.font"].get("enum").is_none());

        // Dynamic enums populate actions from the central CommandRegistry.
        let actions = dynamic_enums().actions;
        assert!(actions.iter().any(|id| id == "dove::OpenSettings"));
        assert!(actions.iter().any(|id| id == "dove::CommandPalette"));

        // Project schema contains only project-allowed settings.
        let proj_schema = project_schema();
        let proj_props = proj_schema["properties"].as_object().unwrap();
        assert!(proj_props.contains_key("editor.tab_size"));
        assert!(!proj_props.contains_key("appearance.theme"));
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

    #[test]
    fn keymap_schema_and_banner_detection_work() {
        let km = keymap_schema();
        assert_eq!(km["$schema"], "https://json-schema.org/draft/2019-09/schema");
        assert_eq!(km["type"], "array");
        let cmds = km["$defs"]["commandId"]["enum"].as_array().unwrap();
        assert!(cmds.iter().any(|v| v == "dove::OpenSettings"));
        assert!(cmds.iter().any(|v| v == "dove::FileFinder"));
        assert!(cmds.iter().any(|v| v == "vim::NormalBefore"));
        assert!(cmds.iter().any(|v| v == "vim::SendKeys"));
        assert!(cmds.iter().any(|v| v == "vim::Operator"));
        assert!(cmds.iter().any(|v| v == "dove::ImportZedKeymap"));

        provide_schema();

        let user_km = crate::first_run::keymap::user_keymap_path();
        assert!(is_keymap_file(&user_km));
        assert!(is_keymap_file(&user_km.with_file_name("keymap.json")));
        assert!(!is_keymap_file(Path::new("/tmp/other/keymap.jsonc")));
        assert!(!is_keymap_file(&user_km.with_file_name("settings.jsonc")));
    }

    #[test]
    fn tasks_schema_and_banner_detection_work() {
        let ts = tasks_schema();
        assert_eq!(ts["$schema"], "https://json-schema.org/draft/2019-09/schema");
        let props = ts["$defs"]["task"]["properties"].as_object().unwrap();
        assert!(props.contains_key("label"));
        assert!(props.contains_key("command"));
        assert!(props.contains_key("reveal"));
        assert!(props.contains_key("hide"));

        provide_schema();

        let user_tasks = crate::task_runner::user_tasks_path();
        assert!(is_tasks_file(&user_tasks));
        assert!(is_tasks_file(&user_tasks.with_file_name("tasks.json")));
        assert!(is_tasks_file(Path::new("/tmp/repo/.dove/tasks.jsonc")));
        assert!(is_tasks_file(Path::new("/tmp/repo/.dove/tasks.json")));
        assert!(!is_tasks_file(Path::new("/tmp/other/tasks.jsonc")));
        assert!(!is_tasks_file(&user_tasks.with_file_name("settings.jsonc")));
    }
}
