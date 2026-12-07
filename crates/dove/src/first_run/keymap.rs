//! Keyboard presets: dove's own shortcuts ([`actions::default_bindings`]),
//! or those of VS Code, JetBrains IDEs or Vim on top of them.
//!
//! A preset is a list of bindings over dove's. GPUI keeps every binding and
//! lets the later one win at the same context depth, so a preset is bound
//! after dove's at startup ([`install`]); switching live ([`switch`]) binds
//! the new preset again, after giving each key the old preset took either
//! back to dove's binding for it or (when dove has none) to nothing.
//!
//! Vim here means Vim's window keys (`Ctrl+W` then `v`, `s`, `q`, `o`) in
//! file panes; dove's editor itself is not modal.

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

/// Bind `keymap` over dove's shortcuts. Call once at startup, after
/// [`actions::bind_keys`].
pub fn install(keymap: Keymap, cx: &mut App) {
    let bindings: Vec<KeyBinding> = preset(keymap).into_iter().map(|bound| bound.binding).collect();
    if !bindings.is_empty() {
        cx.bind_keys(bindings);
    }
}

/// Switch from the bound preset `from` to `to`, live.
pub fn switch(from: Keymap, to: Keymap, cx: &mut App) {
    if from != to {
        cx.bind_keys(switch_bindings(from, to, &actions::default_bindings()));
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
}
