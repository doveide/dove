//! Keyboard presets: dove's own shortcuts ([`actions::default_bindings`]),
//! or those of VS Code, JetBrains IDEs or Vim on top of them; and the
//! user's own shortcuts on top of that (Settings › Keyboard shortcuts).
//!
//! A preset is a list of bindings over dove's. GPUI keeps every binding and
//! lets the later one win at the same context depth, so a preset is bound
//! after dove's at startup ([`install`]); switching live ([`switch`]) binds
//! the new preset again, after giving each key the old preset took either
//! back to dove's binding for it or (when dove has none) to nothing.
//!
//! The user's shortcuts ([`Overrides`], `keyboard.bindings` in settings)
//! give an action other keys, or none. They are bound the same way, after
//! everything else: each changed action's current bindings are switched off
//! one by one (GPUI's `Unbind`), then its new keys bound, or its own again
//! on Reset. What dove binds this way carries [`USER_META`], so the
//! action's own bindings can always be told apart from the user's.
//!
//! Vim here means Vim's window keys (`Ctrl+W` then `v`, `s`, `q`, `o`) in
//! file panes; dove's editor itself is not modal.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui_kit::component::dock::ToggleZoom;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::actions::{
    self, BuildProject, CloseFile, CommandList, CommitStaged, FILE_CONTEXT, FileFinder, NewTerminal, NextProblem,
    OpenSettings, PreviousProblem, QuickFix, RenameSymbol, RunProject, ShowProblems, SplitDown, SplitRight, StopBuild,
    TestProject, ToggleBottomPanel, ToggleExplorer, ToggleGitPanel, ToggleTerminalDock, secondary,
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
    pub const ALL: [Keymap; 4] = [Keymap::Dove, Keymap::VsCode, Keymap::JetBrains, Keymap::Vim];

    pub fn label(self) -> &'static str {
        match self {
            Keymap::Dove => "Dove",
            Keymap::VsCode => "VS Code",
            Keymap::JetBrains => "JetBrains",
            Keymap::Vim => "Vim",
        }
    }

    /// What the preset changes, for its tooltip.
    pub fn summary(self) -> &'static str {
        match self {
            Keymap::Dove => "dove's own shortcuts",
            #[cfg(target_os = "macos")]
            Keymap::VsCode => "F1 commands, Cmd+Shift+E files, Cmd+J terminal, on top of dove's",
            #[cfg(not(target_os = "macos"))]
            Keymap::VsCode => "F1 commands, Ctrl+Shift+E files, Ctrl+J terminal, on top of dove's",
            #[cfg(target_os = "macos")]
            Keymap::JetBrains => {
                "Cmd+Shift+A actions, Cmd+Shift+N files, Alt+1 project, Cmd+K commit, Cmd+F9 build, Shift+F10 run"
            }
            #[cfg(not(target_os = "macos"))]
            Keymap::JetBrains => {
                "Ctrl+Shift+A actions, Ctrl+Shift+N files, Alt+1 project, Ctrl+K commit, Ctrl+F9 build, Shift+F10 run"
            }
            Keymap::Vim => "Ctrl+W then v / s / q / o to split, close and zoom in files",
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
        Keymap::Vim => vec![
            bound("ctrl-w v", SplitRight, file),
            bound("ctrl-w s", SplitDown, file),
            bound("ctrl-w q", CloseFile, file),
            bound("ctrl-w c", CloseFile, file),
            bound("ctrl-w o", ToggleZoom, file),
            bound("ctrl-w n", NewTerminal, file),
        ],
    }
}

/// The settings this module reads.
pub const PRESET_ID: &str = "keyboard.preset";
pub const BINDINGS_ID: &str = "keyboard.bindings";

/// The user's own shortcuts: an action's name ("dove::NewTask") → its keys
/// in GPUI's syntax ("ctrl-shift-n"), or `None` for no shortcut.
pub type Overrides = BTreeMap<String, Option<String>>;

/// Marks the bindings dove adds for the user's shortcuts.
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

/// What is bound now: the preset and the user's shortcuts.
#[derive(Default)]
struct Applied {
    preset: Keymap,
    overrides: Overrides,
}

impl Global for Applied {}

/// The preset the settings pick.
pub fn chosen_preset() -> Keymap {
    crate::settings::store::get(PRESET_ID, None)
}

/// The user's shortcuts as the settings hold them.
pub fn overrides() -> Overrides {
    crate::settings::store::get(BINDINGS_ID, None)
}

/// Bind the chosen preset over dove's shortcuts. Call once at startup,
/// after [`actions::bind_keys`].
pub fn install(cx: &mut App) {
    let keymap = chosen_preset();
    let bindings: Vec<KeyBinding> = preset(keymap).into_iter().map(|bound| bound.binding).collect();
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
    cx.set_global(Applied { preset: keymap, overrides: Overrides::new() });
}

/// Bind the user's own shortcuts. Call once at startup, after every pane
/// bound its keys (a shortcut replaces those).
pub fn install_user_keys(cx: &mut App) {
    apply_overrides(false, cx);
}

/// Switch from the bound preset `from` to `to`, live, and keep it as the
/// chosen one. The user's shortcuts stay on top.
pub fn switch(from: Keymap, to: Keymap, cx: &mut App) {
    if from != to {
        cx.bind_keys(switch_bindings(from, to, &actions::default_bindings()));
        cx.default_global::<Applied>().preset = to;
        apply_overrides(true, cx);
    }
    if chosen_preset() != to {
        let value = serde_json::to_value(to).ok();
        crate::settings::store::set(PRESET_ID, &crate::settings::store::Scope::User, value, cx);
    }
}

/// Bind what the settings say now: the chosen preset and the user's
/// shortcuts (run after either changes).
pub fn sync(cx: &mut App) {
    let to = chosen_preset();
    let from = cx.default_global::<Applied>().preset;
    if from != to {
        cx.bind_keys(switch_bindings(from, to, &actions::default_bindings()));
        cx.default_global::<Applied>().preset = to;
        apply_overrides(true, cx);
    } else {
        apply_overrides(false, cx);
    }
}

/// The actions whose shortcut differs between `old` and `new`.
fn changed_actions<'a>(old: &'a Overrides, new: &'a Overrides) -> BTreeSet<&'a str> {
    old.keys().chain(new.keys()).filter(|name| old.get(*name) != new.get(*name)).map(String::as_str).collect()
}

/// Bind the user's shortcuts that changed since last time; `all`: every one
/// of them (a preset was just bound over them).
fn apply_overrides(all: bool, cx: &mut App) {
    let new = overrides();
    let old = std::mem::take(&mut cx.default_global::<Applied>().overrides);
    let names: Vec<String> = if all {
        old.keys().chain(new.keys()).cloned().collect::<BTreeSet<_>>().into_iter().collect()
    } else {
        changed_actions(&old, &new).into_iter().map(str::to_owned).collect()
    };
    let mut bindings = Vec::new();
    for name in names {
        bindings.extend(rebind(&name, new.get(&name).map(Option::as_deref), cx));
    }
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
    cx.default_global::<Applied>().overrides = new;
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

/// The context a new shortcut for an action holds in: the widest of its own
/// bindings' (no context at all, else the shortest).
fn widest(own: &[KeyBinding]) -> Option<Rc<KeyBindingContextPredicate>> {
    if own.iter().any(|binding| binding.predicate().is_none()) {
        return None;
    }
    own.iter().filter_map(KeyBinding::predicate).min_by_key(|predicate| predicate.to_string().len())
}

/// What to bind so that action `name` has `keys`: `None` its own keys
/// back, `Some(None)` no shortcut, `Some(Some(keys))` those keys.
fn rebind(name: &str, keys: Option<Option<&str>>, cx: &App) -> Vec<KeyBinding> {
    let Ok(action) = cx.build_action(name, None) else { return Vec::new() };
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let own = own_bindings(name, &keymap);
    let unbind = |name: &str, binding: &KeyBinding| {
        KeyBinding::load(&keys_of(binding, cx), Box::new(Unbind(name.to_owned().into())), binding.predicate(), false, None, cx).ok()
    };
    // Everything that runs it now goes off first.
    let mut out: Vec<KeyBinding> = keymap.bindings_for_action(&*action).filter_map(|binding| unbind(name, binding)).collect();
    match keys {
        None => out.extend(own.iter().cloned()),
        Some(None) => {}
        Some(Some(keys)) => out.extend(KeyBinding::load(keys, action.boxed_clone(), widest(&own), false, None, cx).ok()),
    }
    // A twin's same keys go with it: back after it (as dove binds them), or off.
    for (_, alias) in ALIASES.iter().filter(|(first, _)| *first == name) {
        let shared = own_bindings(alias, &keymap).into_iter().filter(|binding| own.iter().any(|mine| same_trigger(mine, binding)));
        match keys {
            None => out.extend(shared),
            Some(_) => out.extend(shared.filter_map(|binding| unbind(alias, &binding))),
        }
    }
    out.into_iter().map(|binding| binding.with_meta(USER_META)).collect()
}

/// Whether two bindings' contexts can hold at once, so the same keys in
/// both collide: no context holds everywhere; otherwise the outermost
/// context ("DoveFile" of "DoveFile > Input") must be the same.
pub fn contexts_overlap(a: Option<&str>, b: Option<&str>) -> bool {
    let outer = |context: &str| context.split(|ch: char| !(ch.is_alphanumeric() || ch == '_')).find(|part| !part.is_empty()).map(str::to_owned);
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

    #[test]
    fn switching_to_a_preset_that_keeps_a_key_leaves_it_bound() {
        // Both bind Ctrl+Shift+A (JetBrains) / nothing else in common: the
        // shared trigger is bound by the new preset, not reset.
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
            // JetBrains has F2 for the next problem, in files too, and
            // renames with Shift+F6.
            let (f2, shift_f6) = match keymap {
                Keymap::JetBrains => ("dove::NextProblem", Some("dove::RenameSymbol")),
                _ => ("dove::RenameSymbol", None),
            };
            assert_eq!(winner(&bindings, "f2", file), Some(f2), "{name}");
            assert_eq!(winner(&bindings, "shift-f6", file), shift_f6, "{name}");
        }
        // Leaving JetBrains gives F2 in a file back to rename.
        let back = keymap_after(Keymap::JetBrains, &[Keymap::VsCode]);
        assert_eq!(winner(&back, "f2", file), Some("dove::RenameSymbol"));
        assert_eq!(winner(&back, "shift-f6", file), Some("zed::NoAction"));
    }

    #[test]
    fn only_the_actions_whose_keys_changed_are_rebound() {
        let old: Overrides = [("dove::NewTask".to_owned(), Some("ctrl-n".to_owned())), ("dove::NewAgent".to_owned(), None)].into();
        let new: Overrides = [("dove::NewTask".to_owned(), Some("ctrl-n".to_owned())), ("dove::GoToLine".to_owned(), Some("ctrl-l".to_owned()))].into();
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
