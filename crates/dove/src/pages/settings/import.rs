//! "Import from VS Code or Cursor" (114753's "Import settings" dialog): it
//! finds the other editor's user settings, key bindings and extensions on
//! this computer and lists what comes across. Editor settings map onto the
//! registry's ids (only values that fit); Keyboard shortcuts switch to the
//! VS Code key layout (Vim's when the Vim extension is there); Theme maps
//! light or dark; Extensions turn on the language servers dove has for the
//! ones built in. dove's settings.json is copied to a backup first.

use std::path::{Path, PathBuf};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value};

use crate::kit;
use crate::{
    first_run::{
        keymap::{self, Keymap, PRESET_ID},
        theme_choice::ThemeChoice,
        vscode,
    },
    settings::{
        registry::{self, Control},
        store::{self, Scope},
    },
    theme::tokens,
};

/// The editors settings come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    VsCode,
    Cursor,
}

impl Source {
    fn folder(self) -> &'static str {
        match self {
            Source::VsCode => "Code",
            Source::Cursor => "Cursor",
        }
    }

    /// Where its extensions are installed (`~/.vscode/extensions`).
    fn extensions_dir(self) -> Option<PathBuf> {
        let home = dove_home::home_dir()?;
        Some(
            home.join(match self {
                Source::VsCode => ".vscode",
                Source::Cursor => ".cursor",
            })
            .join("extensions"),
        )
    }
}

/// VS Code's settings and the registry ids they become, with how a value
/// converts (None: it doesn't fit).
const MAP: &[(&str, &str)] = &[
    ("editor.tabSize", "editor.tab_size"),
    ("editor.insertSpaces", "editor.insert_spaces"),
    ("editor.fontFamily", "appearance.code_font"),
    ("editor.fontSize", "appearance.code_size"),
    ("editor.lineHeight", "appearance.line_height"),
    ("editor.fontLigatures", "appearance.ligatures"),
    ("editor.formatOnSave", "editor.format_on_save"),
    ("editor.autoClosingBrackets", "editor.close_brackets"),
    ("editor.wordWrap", "editor.wrap"),
    ("editor.lineNumbers", "editor.line_numbers"),
    ("editor.minimap.enabled", "editor.minimap"),
    ("editor.guides.indentation", "editor.indent_guides"),
    ("editor.renderWhitespace", "editor.whitespace"),
    ("editor.smoothScrolling", "appearance.smooth_scroll"),
    ("editor.cursorSmoothCaretAnimation", "appearance.smooth_caret"),
    ("editor.quickSuggestions", "editor.complete_as_you_type"),
    ("editor.inlineSuggest.enabled", "editor.ai_suggestions"),
    ("files.trimTrailingWhitespace", "files.trim_trailing_spaces"),
    ("files.insertFinalNewline", "files.final_newline"),
    ("files.autoSave", "files.auto_save"),
    ("files.exclude", "files.hide"),
    ("git.autofetch", "git.fetch_minutes"),
    ("git.postCommitCommand", "git.push_after_commit"),
];

/// Extensions dove has built in: their ids and what dove calls them, with
/// the language server they correspond to (when one).
const BUILT_IN: &[(&str, &str, Option<&str>)] = &[
    ("rust-lang.rust-analyzer", "rust-analyzer", Some("rust")),
    ("esbenp.prettier-vscode", "Prettier", None),
    ("dbaeumer.vscode-eslint", "ESLint", None),
    ("eamodio.gitlens", "GitLens", None),
    ("ms-python.python", "Python", Some("python")),
    ("ms-python.vscode-pylance", "Pylance", Some("python")),
    ("golang.go", "Go", Some("go")),
    ("ms-vscode.cpptools", "C/C++", Some("c")),
    ("llvm-vs-code-extensions.vscode-clangd", "clangd", Some("c")),
    ("tamasfe.even-better-toml", "Even Better TOML", Some("toml")),
    ("redhat.vscode-yaml", "YAML", Some("yaml")),
    ("vscodevim.vim", "Vim", None),
    ("editorconfig.editorconfig", "EditorConfig", None),
];

/// VS Code's `value` for `from` as the registry setting `to` takes it;
/// `object` is the whole settings file (some values depend on another
/// setting, like the auto save delay). A number that lands between a
/// select's choices takes the nearest one.
pub fn convert(from: &str, value: &Value, to: &registry::Setting, object: &Map<String, Value>) -> Option<Value> {
    let value = match (from, value) {
        ("editor.cursorSmoothCaretAnimation", Value::String(mode)) => Value::Bool(mode != "off"),
        ("editor.quickSuggestions", Value::Object(kinds)) => Value::Bool(kinds.values().any(|on| on != &Value::Bool(false) && on != "off")),
        ("editor.renderWhitespace", Value::String(mode)) => Value::from(match mode.as_str() {
            "none" => "none",
            "selection" => "selection",
            // Boundary and trailing show spaces outside selections too: the
            // nearest dove has is every one.
            _ => "all",
        }),
        // On, at a column, or bounded: dove wraps at the editor's edge.
        ("editor.wordWrap", Value::String(mode)) => Value::from(if mode == "off" { "off" } else { "edge" }),
        ("editor.lineNumbers", Value::String(mode)) => Value::from(mode.as_str()),
        // 0 (or less) is "from the font size": dove's own default.
        ("editor.lineHeight", Value::Number(height)) => match height.as_f64()? {
            height if height <= 0. => to.default.value(),
            // Below 8 it is a multiple of the font size; above, pixels.
            ratio if ratio < 8. => Value::from(ratio),
            pixels => Value::from(pixels / object.get("editor.fontSize").and_then(Value::as_f64).unwrap_or(14.)),
        },
        ("editor.autoClosingBrackets", Value::String(mode)) => Value::Bool(mode != "never"),
        ("files.autoSave", Value::String(mode)) => match mode.as_str() {
            "afterDelay" => Value::from(object.get("files.autoSaveDelay").and_then(Value::as_f64).unwrap_or(1000.)),
            "off" => Value::from(0),
            // On focus change or window change: the nearest dove has.
            _ => Value::from(1000),
        },
        ("files.exclude", Value::Object(globs)) => Value::from(
            globs
                .iter()
                .filter(|(_, on)| **on == Value::Bool(true))
                .map(|(glob, _)| glob.trim_start_matches("**/").to_string())
                .collect::<Vec<_>>(),
        ),
        // On ("all" fetches every remote): every `git.autofetchPeriod`
        // seconds, or dove's own default when not set.
        ("git.autofetch", Value::Bool(true) | Value::String(_)) => {
            object.get("git.autofetchPeriod").and_then(Value::as_f64).map_or(to.default.value(), |seconds| Value::from(seconds / 60.))
        }
        ("git.autofetch", Value::Bool(false)) => Value::from(0),
        ("git.postCommitCommand", Value::String(mode)) => Value::Bool(mode == "push" || mode == "sync"),
        (_, value) => value.clone(),
    };
    let value = nearest_choice(to, value);
    fits(to, &value).then_some(value)
}

/// `value` as the nearest of a select's numeric choices (a positive number
/// never becomes 0, which means off); other values as they are.
fn nearest_choice(setting: &registry::Setting, value: Value) -> Value {
    let (Control::Select(choices) | Control::Segmented(choices)) = setting.control else {
        return value;
    };
    let Some(n) = value.as_f64() else {
        return value;
    };
    choices
        .iter()
        .filter_map(|choice| Some((choice.value, choice.value.value().as_f64()?)))
        .filter(|(_, choice)| n <= 0. || *choice > 0.)
        .min_by(|(_, a), (_, b)| (a - n).abs().total_cmp(&(b - n).abs()))
        .map_or(value, |(choice, _)| choice.value())
}

/// Whether `value` is one `setting` can hold.
fn fits(setting: &registry::Setting, value: &Value) -> bool {
    match setting.control {
        Control::Toggle => value.is_boolean(),
        Control::Select(choices) | Control::Segmented(choices) => choices.iter().any(|choice| choice.value.matches(value)),
        Control::Number { min, max, .. } => value.as_f64().is_some_and(|n| (min..=max).contains(&n)),
        Control::Chips { .. } => value.as_array().is_some_and(|items| items.iter().all(Value::is_string)),
        Control::Text { .. } => value.is_string(),
        _ => false,
    }
}

/// What was found of one editor.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// Its settings file was there.
    pub present: bool,
    /// Registry ids with their new values.
    pub settings: Vec<(&'static str, Value)>,
    /// Its settings dove has whose values have no match in dove, as
    /// written there (`editor.lineNumbers: "interval"`).
    pub skipped: Vec<String>,
    pub theme: Option<(String, ThemeChoice)>,
    pub vim: bool,
    pub custom_keys: usize,
    /// The custom ones dove can take: its action and the keys.
    pub keys: Vec<(String, String)>,
    /// Standalone `keymap.jsonc` sections parsed from VS Code's `keybindings.json`
    /// (preserving chords, `when` contexts, `args`, and `-command` unbinds).
    pub keymap_sections: Vec<dove_commands::KeymapSection>,
    /// Number of bindings + unbinds imported into `keymap.jsonc`.
    pub keymap_imported: usize,
    /// Every installed extension's id, and those dove has built in.
    pub extensions: Vec<String>,
    pub built_in: Vec<(&'static str, Option<&'static str>)>,
}

/// Read `source`'s settings, key bindings and extensions.
pub fn find(source: Source) -> Found {
    let mut found = Found::default();
    let user = dove_home::config_dir().map(|dir| dir.join(source.folder()).join("User"));
    let settings = user.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("settings.json")).ok());
    if let Some(text) = settings {
        found.present = true;
        let object: Map<String, Value> = vscode::parse_object(&text).unwrap_or_default();
        (found.settings, found.skipped) = map_settings(&object);
        if let Some(imported) = vscode::parse(&text) {
            found.vim = imported.keymap == Keymap::Vim;
            if let Some(theme) = imported.theme {
                let name = object.get("workbench.colorTheme").and_then(Value::as_str).unwrap_or("System").to_string();
                found.theme = Some((name, theme));
            }
        }
    }
    if let Some(text) = user.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("keybindings.json")).ok()) {
        found.present = true;
        (found.keys, found.custom_keys) = vscode::custom_keys(&text);
        let report = vscode::import_keybindings(&text);
        found.keymap_imported = report.imported_bindings + report.imported_unbinds;
        found.keymap_sections = report.sections;
    }
    if let Some(dir) = source.extensions_dir() {
        found.extensions = installed_extensions(&dir);
        found.present |= !found.extensions.is_empty();
    }
    found.vim |= found.extensions.iter().any(|id| id == "vscodevim.vim");
    found.built_in = BUILT_IN
        .iter()
        .filter(|(id, _, _)| found.extensions.iter().any(|installed| installed.eq_ignore_ascii_case(id)))
        .map(|(_, name, server)| (*name, *server))
        .collect();
    found
}

/// The settings of `object` the registry has, converted; and those whose
/// values don't convert, as written (`editor.lineNumbers: "interval"`).
pub fn map_settings(object: &Map<String, Value>) -> (Vec<(&'static str, Value)>, Vec<String>) {
    let mut settings = Vec::new();
    let mut skipped = Vec::new();
    for (from, to) in MAP {
        let (Some(target), Some(value)) = (registry::find(to), object.get(*from)) else {
            continue;
        };
        match convert(from, value, target, object) {
            Some(converted) => settings.push((target.id, converted)),
            None => {
                let written = value.to_string();
                let written =
                    if written.chars().count() > 30 { format!("{}…", written.chars().take(29).collect::<String>()) } else { written };
                skipped.push(format!("{from}: {written}"));
            }
        }
    }
    (settings, skipped)
}

/// The extension ids in an extensions folder: its folders are
/// `<publisher>.<name>-<version>`.
fn installed_extensions(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            // The version starts at the first "-" followed by a digit (names
            // have dashes too: "rust-lang.rust-analyzer-0.3.2-win32-x64").
            let at = name.match_indices('-').map(|(ix, _)| ix).find(|ix| name[ix + 1..].starts_with(|c: char| c.is_ascii_digit()))?;
            let id = &name[..at];
            id.contains('.').then(|| id.to_lowercase())
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// The dialog.
pub struct ImportDialog {
    source: Source,
    found: Found,
    settings: bool,
    keys: bool,
    theme: bool,
    extensions: bool,
    /// What the import did, once it ran.
    done: Option<String>,
}

impl ImportDialog {
    pub fn new(_: &mut Window, _: &mut Context<Self>) -> Self {
        let vs_code = find(Source::VsCode);
        let (source, found) = if !vs_code.present {
            let cursor = find(Source::Cursor);
            if cursor.present { (Source::Cursor, cursor) } else { (Source::VsCode, vs_code) }
        } else {
            (Source::VsCode, vs_code)
        };
        Self { source, found, settings: true, keys: true, theme: true, extensions: false, done: None }
    }

    fn pick(&mut self, source: Source, cx: &mut Context<Self>) {
        self.source = source;
        self.found = find(source);
        self.done = None;
        cx.notify();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.found.clone();
        let settings = if self.settings { found.settings.as_slice() } else { &[] };
        let said = apply(&found, self.source, Picks { settings, keys: self.keys, theme: self.theme, extensions: self.extensions }, cx);
        crate::workspace::notify(window, cx, crate::project::NoticeLevel::Success, said.clone());
        self.done = Some(said);
        cx.emit(ImportDone);
    }
}

/// What an import brings over of what was found.
pub struct Picks<'a> {
    /// The registry settings to set (some or all of [`Found::settings`]).
    pub settings: &'a [(&'static str, Value)],
    pub keys: bool,
    pub theme: bool,
    pub extensions: bool,
}

/// Bring `picks` over from `source` (settings.json is backed up first);
/// what was done, in a line.
pub fn apply(found: &Found, source: Source, picks: Picks, cx: &mut App) -> String {
    backup();
    let mut parts = Vec::new();
    if !picks.settings.is_empty() {
        for (id, value) in picks.settings {
            store::set(id, &Scope::User, Some(value.clone()), cx);
        }
        parts.push(format!("{} settings", picks.settings.len()));
    }
    if picks.keys && registry::find(PRESET_ID).is_some() {
        let keymap = if found.vim { Keymap::Vim } else { Keymap::VsCode };
        if let Ok(value) = serde_json::to_value(keymap) {
            store::set(PRESET_ID, &Scope::User, Some(value), cx);
            parts.push(format!("{} keys", keymap.label()));
        }
        if !found.keymap_sections.is_empty() {
            match keymap::merge_imported_sections(found.keymap_sections.clone(), cx) {
                Ok(()) => parts.push(format!("{} of your shortcuts", found.keymap_imported.max(found.keys.len()))),
                Err(err) => log::warn!("could not write imported keybindings to keymap.jsonc: {err:#}"),
            }
        } else if !found.keys.is_empty() {
            let mut section = dove_commands::KeymapSection::new(None);
            for (action, keys) in &found.keys {
                section.bindings.insert(keys.clone(), Some(dove_commands::CommandInvocation::new(action.clone())));
            }
            match keymap::merge_imported_sections(vec![section], cx) {
                Ok(()) => parts.push(format!("{} of your shortcuts", found.keys.len())),
                Err(err) => log::warn!("could not write imported keybindings to keymap.jsonc: {err:#}"),
            }
        }
    }
    if picks.theme
        && let Some((theme_name, theme)) = &found.theme
    {
        if let Some(ext_dir) = source.extensions_dir()
            && let Some(theme_path) = vscode::find_extension_theme(&ext_dir, theme_name)
            && crate::theme::import_theme_from_path(&theme_path, cx).is_ok()
        {
            parts.push(format!("the {theme_name} theme"));
        } else {
            store::set("appearance.theme", &Scope::User, Some(Value::from(theme.setting())), cx);
            parts.push("the theme".to_string());
        }
    }
    if picks.extensions && !found.built_in.is_empty() {
        let mut servers = crate::settings::language_servers();
        for language in found.built_in.iter().filter_map(|(_, server)| *server) {
            let server = servers.entry(language.to_string()).or_default();
            server.enabled = true;
            server.dont_ask = false;
        }
        servers.retain(|_, server| !server.is_default());
        let value = (!servers.is_empty()).then(|| serde_json::to_value(&servers).ok()).flatten();
        store::set(crate::pages::settings::editor::LANGUAGE_SERVERS_ID, &Scope::User, value, cx);
        parts.push(format!("{} extensions", found.built_in.len()));
    }
    let from = match source {
        Source::VsCode => "VS Code",
        Source::Cursor => "Cursor",
    };
    let said =
        if parts.is_empty() { format!("Nothing to import from {from}") } else { format!("Imported {} from {from}", parts.join(", ")) };
    match skipped_line(&found.skipped) {
        Some(skipped) => format!("{said}. {skipped}"),
        None => said,
    }
}

/// "Not brought over, no match in Dove: editor.lineNumbers: "interval"."
pub fn skipped_line(skipped: &[String]) -> Option<String> {
    const SHOWN: usize = 4;
    let (first, rest) = skipped.split_at(skipped.len().min(SHOWN));
    let more = if rest.is_empty() { String::new() } else { format!(" and {} more", rest.len()) };
    (!first.is_empty()).then(|| format!("Not brought over, no match in Dove: {}{more}.", first.join(", ")))
}

/// Copy settings.json and keymap.jsonc beside themselves before an import changes them.
fn backup() {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let path = store::user_file();
    if path.exists() {
        let copy = path.with_file_name(format!("settings.backup-{stamp}.json"));
        if let Err(err) = std::fs::copy(&path, &copy) {
            log::warn!("could not back up {}: {err}", path.display());
        }
    }
    let keymap_path = keymap::user_keymap_path();
    if keymap_path.exists() {
        let copy = keymap_path.with_file_name(format!("keymap.backup-{stamp}.jsonc"));
        if let Err(err) = std::fs::copy(&keymap_path, &copy) {
            log::warn!("could not back up {}: {err}", keymap_path.display());
        }
    }
}

/// The dialog closed after importing.
pub struct ImportDone;

impl EventEmitter<ImportDone> for ImportDialog {}

/// "23 settings, like tab size, font, and format on save."
fn settings_line(settings: &[(&'static str, Value)]) -> String {
    if settings.is_empty() {
        return "None that Dove has.".to_string();
    }
    let labels: Vec<String> =
        settings.iter().filter_map(|(id, _)| registry::find(id)).take(3).map(|setting| setting.label.to_lowercase()).collect();
    let like = match labels.as_slice() {
        [] => String::new(),
        [one] => format!(", like {one}"),
        [a, b] => format!(", like {a} and {b}"),
        [a, b, c, ..] => format!(", like {a}, {b}, and {c}"),
    };
    let n = settings.len();
    format!("{n} setting{}{like}.", if n == 1 { "" } else { "s" })
}

/// What Keyboard shortcuts brings over from `from`: the `layout`'s keys and
/// the user's own that dove has a match for. `sentence`: Settings' dialog
/// ("Switches to the VS Code key layout, plus …."); otherwise the first
/// launch's row ("VS Code keys, plus your 62 custom ones").
pub fn keys_line(found: &Found, layout: &str, from: &str, sentence: bool) -> String {
    let base = if sentence { format!("Switches to the {layout} key layout") } else { format!("{layout} keys") };
    let (taken, total) = (found.keys.len(), found.custom_keys);
    let ones = |n: usize| if n == 1 { "custom one" } else { "custom ones" };
    let line = match (taken, total) {
        (_, 0) => base,
        (0, 1) => format!("{base}. Your custom one stays in {from}: its command differs"),
        (0, total) => format!("{base}. Your {total} custom ones stay in {from}: their commands differ"),
        (taken, total) if taken == total => format!("{base}, plus your {total} {}", ones(total)),
        (taken, total) => format!("{base}, plus {taken} of your {total} {} (the rest have no match in Dove)", ones(total)),
    };
    if sentence { format!("{line}.") } else { line }
}

impl Render for ImportDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let found = &self.found;
        let from = match self.source {
            Source::VsCode => "VS Code",
            Source::Cursor => "Cursor",
        };
        let keys_line = keys_line(found, if found.vim { "Vim" } else { "VS Code" }, from, true);
        let settings_with_skipped = match skipped_line(&found.skipped) {
            Some(skipped) => format!("{} {skipped}", settings_line(&found.settings)),
            None => settings_line(&found.settings),
        };
        let theme_line = match &found.theme {
            Some((name, ThemeChoice::System)) => format!("{name} becomes Dove's System (follows light and dark)."),
            Some((name, ThemeChoice::Light)) => format!("{name} becomes Dove's Light."),
            Some((name, ThemeChoice::Dark)) => format!("{name} becomes Dove's Dark."),
            None => "No theme set.".to_string(),
        };
        let extensions_line = if found.extensions.is_empty() {
            "None installed.".to_string()
        } else {
            let names: Vec<&str> = found.built_in.iter().map(|(name, _)| *name).collect();
            format!(
                "{} of {} are built into Dove{}. The rest have no Dove version yet.",
                names.len(),
                found.extensions.len(),
                if names.is_empty() { String::new() } else { format!(": {}", names.join(", ")) }
            )
        };
        let check = |id: &'static str, on: bool, enabled: bool, title: &'static str, line: String, flip: fn(&mut Self)| {
            div()
                .id(id)
                .flex()
                .items_start()
                .gap(px(9.))
                .py(px(6.))
                .when(enabled, |this| this.cursor_pointer())
                .when(!enabled, |this| this.opacity(0.5))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if enabled {
                        flip(this);
                        cx.notify();
                    }
                }))
                .child(kit::checkbox(on && enabled, &t))
                .child(
                    div()
                        .flex_1()
                        // Long lines wrap inside the dialog.
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text).child(title))
                        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text_muted).child(line)),
                )
        };
        let source = |id: &'static str, label: &'static str, which: Source| {
            let on = self.source == which;
            div()
                .id(id)
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(on, |this| this.bg(t.surface_active))
                .on_click(cx.listener(move |this, _, _, cx| this.pick(which, cx)))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .when(on, |this| this.font_weight(FontWeight::MEDIUM).text_color(t.text))
                        .when(!on, |this| this.text_color(t.text_secondary))
                        .child(label),
                )
        };
        let present = found.present;
        let any = (self.settings && !found.settings.is_empty())
            || self.keys
            || (self.theme && found.theme.is_some())
            || (self.extensions && !found.built_in.is_empty());
        let close = cx.listener(|_, _, _, cx| cx.emit(ImportDone));
        div()
            .id("import-backdrop")
            .absolute()
            .inset_0()
            .bg(t.scrim)
            .px(px(16.))
            .flex()
            .justify_center()
            .items_start()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(ImportDone)))
            .child(
                div()
                    .id("import-dialog")
                    .mt(px(40.))
                    .w(px(460.))
                    .max_w_full()
                    .h_auto()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .pt(px(18.))
                    .px(px(20.))
                    .pb(px(16.))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(t.border_default)
                    .bg(t.raised_bg)
                    .shadow(vec![t.drop_shadow(20., 50., 0xc0)])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child("Import settings"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_muted).child("From"))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .p(px(2.))
                                    .rounded(px(7.))
                                    .bg(t.surface_subtle)
                                    .child(source("import-vscode", "VS Code", Source::VsCode))
                                    .child(source("import-cursor", "Cursor", Source::Cursor)),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(if present { t.green } else { t.text_muted })
                                    .child(if present { "found on this computer" } else { "not found on this computer" }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(check(
                                "import-settings",
                                self.settings,
                                !found.settings.is_empty(),
                                "Editor settings",
                                settings_with_skipped,
                                |this| this.settings = !this.settings,
                            ))
                            .child(check("import-keys", self.keys, present, "Keyboard shortcuts", keys_line, |this| this.keys = !this.keys))
                            .child(check("import-theme", self.theme, found.theme.is_some(), "Theme", theme_line, |this| {
                                this.theme = !this.theme
                            }))
                            .child(check(
                                "import-extensions",
                                self.extensions,
                                !found.built_in.is_empty(),
                                "Extensions",
                                extensions_line,
                                |this| this.extensions = !this.extensions,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.text_muted)
                                    .child(self.done.clone().unwrap_or_else(|| "Your current settings are kept as a backup.".to_string())),
                            )
                            .child(
                                div()
                                    .id("import-cancel")
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(t.border_strong)
                                    .cursor_pointer()
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .text_color(t.text)
                                    .on_click(close)
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("import-go")
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(t.text)
                                    .when(!(present && any), |this| this.opacity(0.5))
                                    .when(present && any, |this| this.cursor_pointer())
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.chrome_bg)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if present && any {
                                            this.import(window, cx);
                                        }
                                    }))
                                    .child("Import"),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn auto_save_and_excludes_convert_to_doves_values() {
        let general = |id| crate::pages::settings::general::SETTINGS.iter().find(|setting| setting.id == id).unwrap();
        let none = Map::new();
        let auto_save = general(crate::pages::settings::general::AUTO_SAVE);
        assert_eq!(
            convert("files.autoSave", &json!("afterDelay"), auto_save, &object(json!({"files.autoSaveDelay": 1000}))),
            Some(json!(1000))
        );
        assert_eq!(convert("files.autoSave", &json!("off"), auto_save, &none), Some(json!(0)));
        // A delay dove doesn't offer takes the nearest one, never Off.
        assert_eq!(
            convert("files.autoSave", &json!("afterDelay"), auto_save, &object(json!({"files.autoSaveDelay": 1234}))),
            Some(json!(1000))
        );
        assert_eq!(
            convert("files.autoSave", &json!("afterDelay"), auto_save, &object(json!({"files.autoSaveDelay": 1}))),
            Some(json!(1000))
        );
        let hide = general(crate::pages::settings::general::HIDE);
        assert_eq!(
            convert("files.exclude", &json!({"**/.git": true, "**/dist": false, "out": true}), hide, &none),
            Some(json!([".git", "out"]))
        );
        let trim = general(crate::pages::settings::general::TRIM_TRAILING);
        assert_eq!(convert("files.trimTrailingWhitespace", &json!("yes"), trim, &none), None);
    }

    #[test]
    fn wrap_whitespace_fetch_and_line_height_take_doves_nearest_choice() {
        let (settings, skipped) = map_settings(&object(json!({
            "editor.wordWrap": "bounded",
            "editor.renderWhitespace": "trailing",
            "git.autofetch": true,
            "git.autofetchPeriod": 840,
            "editor.fontSize": 14,
            "editor.lineHeight": 21,
            "editor.lineNumbers": "interval",
        })));
        let get = |id: &str| settings.iter().find(|(known, _)| *known == id).map(|(_, value)| value.clone());
        assert_eq!(get("editor.wrap"), Some(json!("edge")));
        assert_eq!(get("editor.whitespace"), Some(json!("all")));
        assert_eq!(get("git.fetch_minutes"), Some(json!(15)));
        assert_eq!(get("appearance.line_height"), Some(json!(1.5)));
        assert_eq!(skipped, vec![r#"editor.lineNumbers: "interval""#]);
        // On with no period: dove's default; off stays off.
        let (settings, _) = map_settings(&object(json!({"git.autofetch": true})));
        assert_eq!(settings, vec![("git.fetch_minutes", json!(5))]);
        let (settings, _) = map_settings(&object(json!({"git.autofetch": false, "editor.wordWrap": "off"})));
        assert_eq!(settings, vec![("editor.wrap", json!("off")), ("git.fetch_minutes", json!(0))]);
    }

    #[test]
    fn what_was_not_brought_over_is_listed() {
        assert_eq!(skipped_line(&[]), None);
        let skipped: Vec<String> = (1..=6).map(|n| format!("a.b{n}: 0")).collect();
        assert_eq!(skipped_line(&skipped[..1]).as_deref(), Some("Not brought over, no match in Dove: a.b1: 0."));
        assert_eq!(
            skipped_line(&skipped).as_deref(),
            Some("Not brought over, no match in Dove: a.b1: 0, a.b2: 0, a.b3: 0, a.b4: 0 and 2 more.")
        );
    }

    #[test]
    fn the_settings_line_names_a_few() {
        assert_eq!(settings_line(&[]), "None that Dove has.");
        let line = settings_line(&[(crate::pages::settings::general::TRIM_TRAILING, json!(true))]);
        assert_eq!(line, "1 setting, like remove trailing spaces when saving.");
    }

    #[test]
    fn extension_folders_name_their_ids() {
        let dir = std::env::temp_dir().join(format!("dove-import-extensions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["rust-lang.rust-analyzer-0.3.2000-win32-x64", "vscodevim.vim-1.27.0", ".obsolete", "notes"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        let found = installed_extensions(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, vec!["rust-lang.rust-analyzer", "vscodevim.vim"]);
    }

    #[test]
    fn every_mapped_setting_exists() {
        for (from, to) in MAP {
            assert!(registry::find(to).is_some(), "{from} maps to {to}, which no setting has");
        }
    }
}
