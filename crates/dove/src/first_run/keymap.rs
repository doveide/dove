//! Keyboard presets: dove's own shortcuts ([`actions::default_bindings`]),
//! or those of VS Code, JetBrains IDEs or Vim on top of them; and the
//! user's own shortcuts in standalone `<config>/dove/keymap.jsonc` (edited
//! directly or via Settings › Keyboard shortcuts).
//!
//! A preset is a list of bindings over dove's. User shortcuts from
//! `keymap.jsonc` layer on top of defaults + preset in both the GPUI-free
//! [`dove_commands::KeymapDispatcher`] and GPUI's keymap (tagged with
//! [`USER_META`]), with automatic migration from legacy `settings.json`
//! `"keyboard.bindings"` and live hot-reload via [`dove_commands::KeymapWatcher`].

use std::{
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use anyhow::Result;
use dove_commands::{
    BindingSource, KeymapChanged, KeymapDiagnostic, KeymapDispatcher, KeymapDocument, KeymapLoadResult, KeymapSection, KeymapWatcher,
    ensure_keymap_file, load_keymap_file, migrate_legacy_bindings, resolve_keymap_file,
};
use gpui_kit::component::dock::ToggleZoom;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::actions::{
    self, BuildProject, CloseFile, CommandList, CommitStaged, DispatchParameterizedCommand, FILE_CONTEXT, FileFinder, FocusPaneDown,
    FocusPaneLeft, FocusPaneRight, FocusPaneUp, NewTerminal, NextProblem, OpenSettings, PreviousProblem, QuickFix, RenameSymbol,
    RunProject, ShowProblems, SplitDown, SplitRight, StopBuild, TERMINAL_CONTEXT, TestProject, ToggleBottomPanel, ToggleExplorer,
    ToggleGitPanel, ToggleTerminalDock, secondary,
};

/// Which shortcuts dove starts from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Keymap {
    #[default]
    Dove,
    VsCode,
    JetBrains,
    Vim,
}

impl Keymap {
    #[cfg(test)]
    pub const ALL: [Keymap; 4] = [Keymap::Dove, Keymap::VsCode, Keymap::JetBrains, Keymap::Vim];

    pub fn label(self) -> &'static str {
        match self {
            Keymap::Dove => "Dove",
            Keymap::VsCode => "VS Code",
            Keymap::JetBrains => "JetBrains",
            Keymap::Vim => "Vim",
        }
    }
}

const FILE_INPUT: &str = "DoveFile > Input";

/// One binding of a preset, with what it was built from (to unbind it).
struct Bound {
    keys: &'static str,
    context: Option<&'static str>,
    binding: KeyBinding,
}

fn bound<A: Action>(keys: &'static str, action: A, context: Option<&'static str>) -> Bound {
    Bound { keys, context, binding: KeyBinding::new(keys, action, context) }
}

/// Vim's keys to the pane on one side, from any pane but a terminal, where
/// Ctrl+W is the shell's: a chord left bound there would hold it back until
/// the next key.
fn pane_keys<A: Action + Clone>(action: A, keys: [&'static str; 3]) -> impl Iterator<Item = Bound> {
    keys.into_iter().flat_map(move |keys| [bound(keys, action.clone(), None), bound(keys, NoAction, Some(TERMINAL_CONTEXT))])
}

/// The presets' own shortcuts take Cmd on macOS, as their editors do there
/// ([`secondary!`]); Vim's window keys stay on Ctrl.
fn preset(keymap: Keymap) -> Vec<Bound> {
    let file = Some(FILE_CONTEXT);
    match keymap {
        Keymap::Dove => Vec::new(),
        Keymap::VsCode => vec![
            bound("f1", CommandList, None),
            bound(secondary!("shift-e"), ToggleExplorer, None),
            bound(secondary!("j"), ToggleBottomPanel, None),
        ],
        Keymap::JetBrains => vec![
            bound(secondary!("shift-a"), CommandList, None),
            bound(secondary!("shift-n"), FileFinder, None),
            bound(secondary!("e"), FileFinder, None),
            bound("alt-1", ToggleExplorer, None),
            bound("alt-9", ToggleGitPanel, None),
            bound("alt-6", ShowProblems, None),
            bound("alt-f12", ToggleTerminalDock, None),
            bound(secondary!("k"), CommitStaged, None),
            bound(secondary!("alt-s"), OpenSettings, None),
            bound(secondary!("f9"), BuildProject, None),
            bound("shift-f10", RunProject, None),
            bound(secondary!("shift-f10"), TestProject, None),
            bound(secondary!("f2"), StopBuild, None),
            bound("f2", NextProblem, None),
            // Over dove's F2 in a file pane (rename), which is Shift+F6 here.
            bound("f2", NextProblem, file),
            bound("shift-f6", RenameSymbol, file),
            bound("shift-f2", PreviousProblem, None),
            bound(secondary!("f4"), CloseFile, file),
            bound("alt-enter", QuickFix, Some(FILE_INPUT)),
        ],
        Keymap::Vim => {
            let mut keys = vec![
                bound("ctrl-w v", SplitRight, file),
                bound("ctrl-w s", SplitDown, file),
                bound("ctrl-w q", CloseFile, file),
                bound("ctrl-w c", CloseFile, file),
                bound("ctrl-w o", ToggleZoom, file),
                bound("ctrl-w n", NewTerminal, file),
            ];
            // The letter last: menus and the palette show the latest binding.
            keys.extend(pane_keys(FocusPaneLeft, ["ctrl-w left", "ctrl-w ctrl-h", "ctrl-w h"]));
            keys.extend(pane_keys(FocusPaneDown, ["ctrl-w down", "ctrl-w ctrl-j", "ctrl-w j"]));
            keys.extend(pane_keys(FocusPaneUp, ["ctrl-w up", "ctrl-w ctrl-k", "ctrl-w k"]));
            keys.extend(pane_keys(FocusPaneRight, ["ctrl-w right", "ctrl-w ctrl-l", "ctrl-w l"]));
            keys
        }
    }
}

/// The settings this module reads.
pub const PRESET_ID: &str = "keyboard.preset";
pub const BINDINGS_ID: &str = "keyboard.bindings";

/// Legacy user shortcuts format (`settings.json` `"keyboard.bindings"`):
/// an action's name ("dove::NewTask") → its keys in GPUI's syntax
/// ("ctrl-shift-n"), or `None` for no shortcut.
pub type Overrides = BTreeMap<String, Option<String>>;

/// Marks the bindings dove adds for the user's shortcuts (`keymap.jsonc`).
pub const USER_META: KeyBindingMetaIndex = KeyBindingMetaIndex(0xd0e);

/// Twins bound to the same keys that do the same thing (Ctrl B: the
/// sidebar, and the explorer for its pin): the first is the one listed and
/// changed; its keys that the second shares follow it.
const ALIASES: &[(&str, &str)] = &[("dove::ToggleSidebar", "dove::ToggleExplorer")];

/// Whether `name` is the second of [`ALIASES`]: its shared keys are its
/// twin's.
pub fn is_alias(name: &str) -> bool {
    ALIASES.iter().any(|(_, alias)| *alias == name)
}

fn twins(a: &str, b: &str) -> bool {
    a == b || ALIASES.iter().any(|(first, second)| (*first == a && *second == b) || (*first == b && *second == a))
}

/// Process-wide snapshot of the latest `keymap.jsonc` load result, readable by
/// UI surfaces such as the editor banner and Settings › Keyboard shortcuts.
#[derive(Default)]
struct KeymapCache {
    result: KeymapLoadResult,
    watcher: Option<Arc<KeymapWatcher>>,
}

static KEYMAP_CACHE: LazyLock<Mutex<KeymapCache>> = LazyLock::new(Mutex::default);

/// Global GPUI state holding the active preset and the layered GPUI-free
/// [`KeymapDispatcher`] (defaults -> preset -> user `keymap.jsonc`).
#[derive(Default)]
struct Applied {
    preset: Keymap,
    dispatcher: KeymapDispatcher,
    _watcher: Option<Arc<KeymapWatcher>>,
}

impl Global for Applied {}

/// Path to the user's standalone keymap file (`<config>/dove/keymap.jsonc`,
/// falling back to `keymap.json` if only that file exists).
pub fn user_keymap_path() -> PathBuf {
    resolve_keymap_file(&crate::settings::config_dir())
}

/// Ensure the user's `keymap.jsonc` exists on disk (writing the starter
/// template if missing) and return its path.
pub fn ensure_user_keymap_file() -> Result<PathBuf> {
    let path = user_keymap_path();
    ensure_keymap_file(&path)?;
    Ok(path)
}

/// Current JSONC syntax error in `keymap.jsonc`, if any.
pub fn user_keymap_error() -> Option<String> {
    let cache = KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.result.parse_error.as_ref().map(ToString::to_string)
}

/// Current per-entry validation diagnostics from `keymap.jsonc`.
pub fn user_keymap_diagnostics() -> Vec<KeymapDiagnostic> {
    let cache = KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.result.diagnostics.clone()
}

/// Current editable [`KeymapDocument`] backed by the latest valid sections of
/// `keymap.jsonc`.
pub fn user_keymap_document() -> KeymapDocument {
    let cache = KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    KeymapDocument::from_sections(cache.result.sections.clone())
}

/// Load the user's `keymap.jsonc` directly from disk for editing.
/// Returns `Err` if the file has a syntax error or cannot be read so UI edits
/// never clobber a broken file with cached sections.
pub fn load_user_keymap_document() -> Result<KeymapDocument> {
    let path = user_keymap_path();
    KeymapDocument::load(&path)
}

/// Current layered [`KeymapDispatcher`] (defaults -> preset -> user `keymap.jsonc`).
// Exposed for command dispatch and future Vim/task chord resolution (#494/#567).
#[allow(dead_code)]
pub fn dispatcher(cx: &App) -> KeymapDispatcher {
    cx.try_global::<Applied>().map(|a| a.dispatcher.clone()).unwrap_or_else(crate::commands::default_keymap_dispatcher)
}

/// The preset the settings pick.
pub fn chosen_preset() -> Keymap {
    crate::settings::store::get(PRESET_ID, None)
}

/// Legacy `keyboard.bindings` overrides from `settings.jsonc` (used for
/// one-time automatic migration into `keymap.jsonc`).
pub fn overrides() -> Overrides {
    crate::settings::store::get(BINDINGS_ID, None)
}

/// Bind the chosen preset over dove's shortcuts. Call once at startup,
/// after [`actions::bind_keys`].
pub fn install(cx: &mut App) {
    let keymap = chosen_preset();
    let preset_bindings: Vec<KeyBinding> = preset(keymap).into_iter().map(|bound| bound.binding).collect();
    if !preset_bindings.is_empty() {
        cx.bind_keys(preset_bindings.clone());
    }
    let dispatcher = crate::commands::build_keymap_dispatcher(&preset_bindings, &[]);
    cx.set_global(Applied { preset: keymap, dispatcher, _watcher: None });
}

/// Migrate legacy `settings.json` `"keyboard.bindings"` into `keymap.jsonc`
/// when no keymap file exists yet, load `keymap.jsonc`, bind user shortcuts on
/// top of every built-in and preset binding, and start the live `KeymapWatcher`.
pub fn install_user_keys(cx: &mut App) {
    migrate_legacy_if_needed(cx);
    reload_from_disk(cx);
    start_watcher(cx);
}

/// If `<config>/dove/keymap.jsonc` (or `keymap.json`) does not exist yet and
/// legacy `settings.jsonc` `"keyboard.bindings"` has entries, migrate them
/// automatically into `keymap.jsonc` without losing any user overrides.
fn migrate_legacy_if_needed(cx: &App) {
    let path = user_keymap_path();
    if path.exists() {
        return;
    }
    let legacy = overrides();
    if legacy.is_empty() {
        return;
    }
    let keymap_rc = cx.key_bindings();
    let keymap_ref = keymap_rc.borrow();
    let sections = migrate_legacy_bindings(&legacy, |action| {
        own_bindings(action, &keymap_ref)
            .into_iter()
            .map(|binding| (keys_of(&binding, cx), binding.predicate().map(|p| p.to_string())))
            .collect()
    });
    if sections.is_empty() {
        return;
    }
    let doc = KeymapDocument::from_sections(sections);
    match doc.save_atomic(&path) {
        Ok(()) => log::info!("migrated legacy keyboard.bindings to {}", path.display()),
        Err(err) => log::warn!("could not migrate legacy keyboard.bindings to {}: {err:#}", path.display()),
    }
}

/// Re-read `keymap.jsonc` from disk and apply its valid sections to GPUI and
/// the global [`KeymapDispatcher`].
pub fn reload_from_disk(cx: &mut App) {
    let path = user_keymap_path();
    let loaded = load_keymap_file(&path, BindingSource::User, Some(crate::commands::registry()));
    apply_load_result(loaded, false, cx);
}

/// Save `doc` atomically to `keymap.jsonc`, suppress redundant watcher echo,
/// and immediately apply the updated shortcuts live.
pub fn save_user_keymap_document(doc: &KeymapDocument, cx: &mut App) -> Result<()> {
    let path = user_keymap_path();
    doc.save_atomic(&path)?;
    if let Some(watcher) = KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner).watcher.clone() {
        watcher.record_internal_write(&path);
    }
    let loaded = load_keymap_file(&path, BindingSource::User, Some(crate::commands::registry()));
    apply_load_result(loaded, false, cx);
    cx.refresh_windows();
    Ok(())
}

/// Merge imported [`KeymapSection`]s (e.g. from VS Code `keybindings.json`)
/// into the user's `keymap.jsonc` and apply them live.
pub fn merge_imported_sections(sections: Vec<KeymapSection>, cx: &mut App) -> Result<()> {
    if sections.is_empty() {
        return Ok(());
    }
    let mut doc = load_user_keymap_document()?;
    doc.merge_sections(sections);
    save_user_keymap_document(&doc, cx)
}

/// Start the OS file watcher on `<config>/dove/` so edits to `keymap.jsonc` or
/// `keymap.json` hot-reload automatically.
pub fn start_watcher(cx: &mut App) {
    if cx.default_global::<Applied>()._watcher.is_some() {
        return;
    }
    let (tx, rx) = smol::channel::unbounded::<KeymapChanged>();
    let config_dir = crate::settings::config_dir();
    let registry = Arc::new(crate::commands::build_registry());
    let watcher = match KeymapWatcher::start(config_dir, Some(registry), move |event| {
        let _ = tx.try_send(event);
    }) {
        Ok(w) => Arc::new(w),
        Err(err) => {
            log::warn!("could not start keymap.jsonc watcher: {err:#}");
            return;
        }
    };
    KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner).watcher = Some(watcher.clone());
    cx.default_global::<Applied>()._watcher = Some(watcher);

    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| {
                apply_load_result(event.result, event.kept_previous, cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// Bind what the settings say now: the chosen preset and `keymap.jsonc` on top
/// (run after `keyboard.preset` or legacy `keyboard.bindings` changes).
pub fn sync(cx: &mut App) {
    let to = chosen_preset();
    let from = cx.default_global::<Applied>().preset;
    if from != to {
        // Strip USER_META before applying preset switch so preset bindings stay in the base layer.
        let base: Vec<KeyBinding> = {
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            keymap.bindings().filter(|b| b.meta() != Some(USER_META)).cloned().collect()
        };
        cx.clear_key_bindings();
        cx.bind_keys(base);
        cx.bind_keys(switch_bindings(from, to, &actions::default_bindings()));
        cx.default_global::<Applied>().preset = to;
        if to == Keymap::Vim {
            crate::settings::store::set(
                crate::vim::settings::VIM_ENABLED,
                &crate::settings::store::Scope::User,
                Some(serde_json::Value::Bool(true)),
                cx,
            );
        }
    }
    migrate_legacy_if_needed(cx);
    reload_from_disk(cx);
    crate::vim::settings::sync(cx);
    cx.refresh_windows();
}

/// Apply a [`KeymapLoadResult`] to the cache, GPUI keymap, and global
/// [`KeymapDispatcher`]. When `kept_previous` is `true` (broken JSONC syntax),
/// previous valid GPUI bindings remain active while the parse error is exposed
/// to the editor banner.
fn apply_load_result(loaded: KeymapLoadResult, kept_previous: bool, cx: &mut App) {
    let effective = {
        let mut cache = KEYMAP_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if kept_previous {
            // Preserve previously loaded entries/sections while surfacing the new parse error.
            let prev_entries = cache.result.entries.clone();
            let prev_sections = cache.result.sections.clone();
            cache.result = KeymapLoadResult {
                entries: if loaded.entries.is_empty() { prev_entries } else { loaded.entries },
                sections: if loaded.sections.is_empty() { prev_sections } else { loaded.sections },
                diagnostics: loaded.diagnostics,
                parse_error: loaded.parse_error,
            };
            return;
        }
        if loaded.parse_error.is_some() {
            // Initial load encountered a broken file: keep existing default/preset bindings.
            cache.result.parse_error = loaded.parse_error;
            cache.result.diagnostics = loaded.diagnostics;
            return;
        }
        cache.result = loaded.clone();
        loaded
    };

    let user_gpui_bindings = project_sections_to_gpui(&effective.sections, cx);
    replace_user_gpui_bindings(user_gpui_bindings, cx);

    let preset_kind = cx.default_global::<Applied>().preset;
    let preset_bindings: Vec<KeyBinding> = preset(preset_kind).into_iter().map(|b| b.binding).collect();
    cx.default_global::<Applied>().dispatcher = crate::commands::build_keymap_dispatcher(&preset_bindings, &effective.entries);
    crate::vim::settings::sync(cx);
}

/// Replace all [`USER_META`] bindings in GPUI cleanly without disturbing any
/// built-in, pane, terminal, or preset bindings.
fn replace_user_gpui_bindings(user_bindings: Vec<KeyBinding>, cx: &mut App) {
    let base: Vec<KeyBinding> = {
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        keymap.bindings().filter(|b| b.meta() != Some(USER_META)).cloned().collect()
    };
    cx.clear_key_bindings();
    cx.bind_keys(base);
    if !user_bindings.is_empty() {
        cx.bind_keys(user_bindings);
    }
}

/// Project user `keymap.jsonc` sections into GPUI [`KeyBinding`]s tagged with
/// [`USER_META`], including multi-keystroke chords, context predicates,
/// explicit unbinds, and parameterized commands.
fn project_sections_to_gpui(sections: &[KeymapSection], cx: &App) -> Vec<KeyBinding> {
    let mut out = Vec::new();

    for section in sections {
        // Sections targeting Vim modes (`vim_mode` or `VimControl`) are owned
        // exclusively by `dove-vim` inside `FilePanel::vim_key_down` (which
        // implements `timeout_ms` prefix ambiguity for chords like `j k`,
        // non-recursive `vim::SendKeys`, custom `vim::Operator` motions, and
        // `AppCommand` dispatch). Projecting them into GPUI's keymap would
        // intercept keystrokes before `capture_key_down`.
        if section.context.as_deref().is_some_and(|expr| !dove_vim::mapping_modes_from_context(Some(expr)).is_empty()) {
            continue;
        }
        let predicate = match section.context.as_deref() {
            None => None,
            Some(expr) => match gpui_kit::KeyBindingContextPredicate::parse(expr) {
                Ok(pred) => Some(Rc::new(pred)),
                Err(err) => {
                    log::debug!("skipping GPUI projection for context `{expr}`: {err}");
                    continue;
                }
            },
        };

        // Project `unbind` entries first so later `bindings` in the same section win.
        for (keys, action_opt) in &section.unbind {
            let action: Box<dyn Action> = match action_opt {
                Some(name) => Box::new(Unbind(name.clone().into())),
                None => Box::new(NoAction),
            };
            if let Ok(binding) = KeyBinding::load(keys, action, predicate.clone(), false, None, cx) {
                out.push(binding.with_meta(USER_META));
            }
            if let Some(name) = action_opt {
                for (_, alias) in ALIASES.iter().filter(|(first, _)| first == name) {
                    if let Ok(binding) =
                        KeyBinding::load(keys, Box::new(Unbind((*alias).to_owned().into())), predicate.clone(), false, None, cx)
                    {
                        out.push(binding.with_meta(USER_META));
                    }
                }
            }
        }

        // Project `bindings` entries (`null` -> `NoAction`, string / `[action, args]` -> action).
        for (keys, rhs) in &section.bindings {
            let action: Box<dyn Action> = match rhs {
                None => Box::new(NoAction),
                Some(inv) => match crate::commands::resolve_action(inv, cx) {
                    Ok(resolved) => resolved,
                    Err(_) => Box::new(DispatchParameterizedCommand::from_invocation(inv)),
                },
            };
            if let Ok(binding) = KeyBinding::load(keys, action, predicate.clone(), false, None, cx) {
                out.push(binding.with_meta(USER_META));
            }
        }
    }

    out
}

/// The keys of `binding` in GPUI's syntax ("ctrl-k ctrl-s").
pub fn keys_of(binding: &KeyBinding, cx: &App) -> String {
    let os = cx.platform_info().os;
    binding.keystrokes().iter().map(|keystroke| keystroke.inner().unparse(os)).collect::<Vec<_>>().join(" ")
}

/// The action's own bindings (not the user's), each still the one its
/// keys run in its context: a later binding of the same keys and context
/// (a preset switched since) replaced it otherwise.
pub fn own_bindings(name: &str, keymap: &gpui_kit::Keymap) -> Vec<KeyBinding> {
    let all: Vec<&KeyBinding> = keymap.bindings().collect();
    let mut out: Vec<KeyBinding> = Vec::new();
    for (ix, binding) in all.iter().enumerate() {
        if binding.meta() == Some(USER_META) || binding.action().name() != name {
            continue;
        }
        let replaced = all[ix + 1..]
            .iter()
            .any(|later| later.meta() != Some(USER_META) && same_trigger(later, binding) && !twins(later.action().name(), name));
        if !replaced && !out.iter().any(|kept| same_trigger(kept, binding)) {
            out.push((*binding).clone());
        }
    }
    out
}

/// Whether two bindings' contexts can hold at once, so the same keys in
/// both collide: no context holds everywhere; otherwise the outermost
/// context ("DoveFile" of "DoveFile > Input") must be the same.
pub fn contexts_overlap(a: Option<&str>, b: Option<&str>) -> bool {
    let outer =
        |context: &str| context.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')).find(|part| !part.is_empty()).map(str::to_owned);
    match (a, b) {
        (None, _) | (_, None) => true,
        (Some(a), Some(b)) => outer(a) == outer(b),
    }
}

fn same_trigger(a: &KeyBinding, b: &KeyBinding) -> bool {
    a.keystrokes() == b.keystrokes() && a.predicate() == b.predicate()
}

/// What to bind to go from `from` to `to`: each key `from` took and `to`
/// doesn't goes back to dove's binding in `defaults` (or to nothing),
/// then `to`'s own.
fn switch_bindings(from: Keymap, to: Keymap, defaults: &[KeyBinding]) -> Vec<KeyBinding> {
    let new = preset(to);
    let mut out = Vec::new();
    for old in preset(from) {
        if new.iter().any(|bound| same_trigger(&bound.binding, &old.binding)) {
            continue;
        }
        match defaults.iter().find(|default| same_trigger(default, &old.binding)) {
            Some(default) => out.push(default.clone()),
            None => out.push(KeyBinding::new(old.keys, NoAction, old.context)),
        }
    }
    out.extend(new.into_iter().map(|bound| bound.binding));
    out
}

/// The actions whose shortcut differs between two legacy override maps.
#[cfg(test)]
fn changed_actions<'a>(old: &'a Overrides, new: &'a Overrides) -> std::collections::BTreeSet<&'a str> {
    old.keys().chain(new.keys()).filter(|name| old.get(*name) != new.get(*name)).map(String::as_str).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    /// `keys` in `context` → the action name that wins (the last binding).
    fn winner(bindings: &[KeyBinding], keys: &'static str, context: Option<&'static str>) -> Option<&'static str> {
        let probe = KeyBinding::new(keys, NoAction, context);
        bindings.iter().rev().find(|binding| same_trigger(binding, &probe)).map(|binding| binding.action().name())
    }

    /// The keymap after startup with `first`, then each switch in turn.
    fn keymap_after(first: Keymap, switches: &[Keymap]) -> Vec<KeyBinding> {
        let defaults = actions::default_bindings();
        let mut all = defaults.clone();
        all.extend(preset(first).into_iter().map(|bound| bound.binding));
        let mut current = first;
        for next in switches {
            all.extend(switch_bindings(current, *next, &defaults));
            current = *next;
        }
        all
    }

    #[test]
    fn presets_override_doves_keys() {
        let jetbrains = keymap_after(Keymap::JetBrains, &[]);
        assert_eq!(winner(&jetbrains, secondary!("k"), None), Some("dove::CommitStaged"));
        assert_eq!(winner(&jetbrains, "alt-1", None), Some("dove::ToggleExplorer"));
        let dove = keymap_after(Keymap::Dove, &[]);
        assert_eq!(winner(&dove, secondary!("k"), None), Some("dove::CommandPalette"));
        assert_eq!(winner(&dove, "alt-1", None), Some("dove::FocusBlock1"));
    }

    #[test]
    fn switching_gives_keys_back_to_dove_or_to_nothing() {
        let back = keymap_after(Keymap::JetBrains, &[Keymap::Dove]);
        assert_eq!(winner(&back, secondary!("k"), None), Some("dove::CommandPalette"));
        assert_eq!(winner(&back, "alt-1", None), Some("dove::FocusBlock1"));
        // Dove has no Ctrl+F9 (Cmd+F9): it does nothing again.
        assert_eq!(winner(&back, secondary!("f9"), None), Some("zed::NoAction"));

        let vscode = keymap_after(Keymap::Vim, &[Keymap::JetBrains, Keymap::VsCode]);
        assert_eq!(winner(&vscode, secondary!("j"), None), Some("dove::ToggleBottomPanel"));
        assert_eq!(winner(&vscode, secondary!("k"), None), Some("dove::CommandPalette"));
        assert_eq!(winner(&vscode, "ctrl-w v", Some(FILE_CONTEXT)), Some("zed::NoAction"));
        // Dove's own close was never taken.
        assert_eq!(winner(&vscode, secondary!("w"), None), Some("dock::ClosePanel"));
    }

    /// What `keys` runs with the focus under `contexts` (outermost first),
    /// and whether they wait for another key.
    fn pressed(keymap: &gpui_kit::Keymap, keys: &'static str, contexts: &[&str]) -> (Option<&'static str>, bool) {
        let keys: Vec<Keystroke> = keys.split(' ').map(|key| Keystroke::parse(key).unwrap()).collect();
        let stack: Vec<KeyContext> = contexts.iter().map(|context| KeyContext::parse(context).unwrap()).collect();
        let (bindings, waits) = keymap.bindings_for_input(&keys, &stack);
        (bindings.first().map(|binding| binding.action().name()), waits)
    }

    #[test]
    fn vims_window_keys_move_between_panes_and_leave_the_shell_its_ctrl_w() {
        let vim = gpui_kit::Keymap::new(keymap_after(Keymap::Vim, &[]));
        let editor = ["Root", "DoveWorkspace", FILE_CONTEXT, "Input"];
        let files = ["Root", "DoveWorkspace", "DoveExplorer"];
        let chat = ["Root", "DoveWorkspace", actions::AGENTS_PANEL_CONTEXT, "DoveComposer", "Input"];
        for contexts in [&editor[..], &files[..], &chat[..]] {
            assert!(pressed(&vim, "ctrl-w", contexts).1, "Ctrl+W waits for the next key in {contexts:?}");
            for (keys, action) in [
                (["ctrl-w h", "ctrl-w ctrl-h", "ctrl-w left"], "dove::FocusPaneLeft"),
                (["ctrl-w j", "ctrl-w ctrl-j", "ctrl-w down"], "dove::FocusPaneDown"),
                (["ctrl-w k", "ctrl-w ctrl-k", "ctrl-w up"], "dove::FocusPaneUp"),
                (["ctrl-w l", "ctrl-w ctrl-l", "ctrl-w right"], "dove::FocusPaneRight"),
            ] {
                for keys in keys {
                    assert_eq!(pressed(&vim, keys, contexts), (Some(action), false), "{keys} in {contexts:?}");
                }
            }
        }
        // In a terminal Ctrl+W reaches the shell at once.
        let terminal = ["Root", "DoveWorkspace", TERMINAL_CONTEXT];
        assert_eq!(pressed(&vim, "ctrl-w", &terminal), (None, false));
        // Another preset gives Ctrl+W back whole.
        let back = gpui_kit::Keymap::new(keymap_after(Keymap::Vim, &[Keymap::Dove]));
        assert!(!pressed(&back, "ctrl-w", &files).1);
        assert_eq!(pressed(&back, "ctrl-w h", &files), (None, false));
    }

    #[test]
    fn switching_to_a_preset_that_keeps_a_key_leaves_it_bound() {
        let bindings = switch_bindings(Keymap::JetBrains, Keymap::JetBrains, &actions::default_bindings());
        assert_eq!(bindings.len(), preset(Keymap::JetBrains).len());
        assert!(switch_bindings(Keymap::Dove, Keymap::Dove, &actions::default_bindings()).is_empty());
    }

    #[test]
    fn the_editor_keys_under_every_preset() {
        let file = Some(FILE_CONTEXT);
        for keymap in Keymap::ALL {
            let bindings = keymap_after(keymap, &[]);
            let name = keymap.label();
            assert_eq!(winner(&bindings, "alt-shift-f", file), Some("dove::FormatDocument"), "{name}");
            assert_eq!(winner(&bindings, secondary!("shift-o"), None), Some("dove::GoToSymbol"), "{name}");
            assert_eq!(winner(&bindings, secondary!("t"), None), Some("dove::GoToProjectSymbol"), "{name}");
            let (f2, shift_f6) = match keymap {
                Keymap::JetBrains => ("dove::NextProblem", Some("dove::RenameSymbol")),
                _ => ("dove::RenameSymbol", None),
            };
            assert_eq!(winner(&bindings, "f2", file), Some(f2), "{name}");
            assert_eq!(winner(&bindings, "shift-f6", file), shift_f6, "{name}");
        }
        let back = keymap_after(Keymap::JetBrains, &[Keymap::VsCode]);
        assert_eq!(winner(&back, "f2", file), Some("dove::RenameSymbol"));
        assert_eq!(winner(&back, "shift-f6", file), Some("zed::NoAction"));
    }

    #[test]
    fn only_the_actions_whose_keys_changed_are_rebound() {
        let old: Overrides = [("dove::NewTask".to_owned(), Some("ctrl-n".to_owned())), ("dove::NewAgent".to_owned(), None)].into();
        let new: Overrides =
            [("dove::NewTask".to_owned(), Some("ctrl-n".to_owned())), ("dove::GoToLine".to_owned(), Some("ctrl-l".to_owned()))].into();
        let changed: Vec<&str> = changed_actions(&old, &new).into_iter().collect();
        assert_eq!(changed, ["dove::GoToLine", "dove::NewAgent"], "NewAgent got its own keys back, GoToLine new ones");
        assert!(changed_actions(&new, &new).is_empty());
    }

    #[test]
    fn keys_collide_where_their_contexts_can_both_hold() {
        assert!(contexts_overlap(None, Some("DoveEmptyEditor")), "a key everywhere collides with any context");
        assert!(contexts_overlap(Some("DoveFile > Input"), Some("DoveFile")));
        assert!(!contexts_overlap(Some("DoveFile"), Some("DoveFlowCanvas")));
        assert!(!contexts_overlap(Some("Terminal"), Some("DoveChanges")));
    }
}
