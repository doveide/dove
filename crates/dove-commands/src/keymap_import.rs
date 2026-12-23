//! Importers for external editor keymaps into Dove's standalone `keymap.jsonc`
//! format:
//! - VS Code (`keybindings.json`, including `-command` unbinds, `when` clauses,
//!   chords, and `args`)
//! - Zed (`keymap.json`, preserving `vim::*` actions, context predicates,
//!   multi-keystroke chords, parameterized actions, and unbinds)
//!
//! 100% GPUI-free.

use dove_config::jsonc;
use dove_types::KeyBindingContextPredicate;
use serde_json::Value;

use crate::{
    keymap::{BindingSource, format_sequence, parse_sequence},
    keymap_file::{KeymapDocument, KeymapSection, parse_keymap_jsonc},
    registry::CommandInvocation,
};

/// Result of importing keybindings from VS Code or Zed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeymapImportReport {
    pub sections: Vec<KeymapSection>,
    pub imported_bindings: usize,
    pub imported_unbinds: usize,
    pub skipped: usize,
    pub total_entries: usize,
}

/// VS Code command ID -> canonical Dove command ID mapping.
const VSCODE_COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.showCommands", "dove::CommandList"),
    ("workbench.action.quickOpen", "dove::FileFinder"),
    ("workbench.action.openSettings", "dove::OpenSettings"),
    ("workbench.action.openGlobalKeybindings", "dove::OpenKeyboardShortcuts"),
    ("workbench.action.zoomIn", "dove::IncreaseTextSize"),
    ("editor.action.fontZoomIn", "dove::IncreaseTextSize"),
    ("workbench.action.zoomOut", "dove::DecreaseTextSize"),
    ("editor.action.fontZoomOut", "dove::DecreaseTextSize"),
    ("workbench.action.zoomReset", "dove::ResetTextSize"),
    ("workbench.action.findInFiles", "dove::FindInFiles"),
    ("workbench.view.search", "dove::FindInFiles"),
    ("actions.find", "dove::FindInFile"),
    ("workbench.action.terminal.new", "dove::NewTerminal"),
    ("workbench.action.terminal.toggleTerminal", "dove::ToggleTerminalDock"),
    ("workbench.action.splitEditor", "dove::SplitRight"),
    ("workbench.action.splitEditorRight", "dove::SplitRight"),
    ("workbench.action.splitEditorDown", "dove::SplitDown"),
    ("workbench.action.toggleSidebarVisibility", "dove::ToggleSidebar"),
    ("workbench.view.explorer", "dove::ToggleExplorer"),
    ("workbench.action.togglePanel", "dove::ToggleBottomPanel"),
    ("workbench.action.toggleMaximizedPanel", "dove::MaximizeBottomPanel"),
    ("workbench.action.navigateBack", "dove::GoBack"),
    ("workbench.action.navigateForward", "dove::GoForward"),
    ("workbench.view.scm", "dove::ToggleGitPanel"),
    ("workbench.action.files.openFolder", "dove::OpenFolder"),
    ("workbench.action.files.save", "dove::SaveFile"),
    ("workbench.action.files.saveAll", "dove::SaveAll"),
    ("workbench.action.closeActiveEditor", "dove::CloseFile"),
    ("workbench.action.nextEditor", "dove::NextTab"),
    ("workbench.action.previousEditor", "dove::PreviousTab"),
    ("markdown.showPreview", "dove::OpenMarkdownPreview"),
    ("copyFilePath", "dove::CopyPath"),
    ("copyRelativeFilePath", "dove::CopyRelativePath"),
    ("editor.action.commentLine", "dove::ToggleComments"),
    ("editor.action.addCommentLine", "dove::ToggleComments"),
    ("editor.action.removeCommentLine", "dove::ToggleComments"),
    ("editor.action.formatDocument", "dove::FormatDocument"),
    ("editor.action.selectAll", "dove::SelectAll"),
    ("editor.action.quickFix", "dove::QuickFix"),
    ("editor.action.rename", "dove::RenameSymbol"),
    ("editor.action.goToReferences", "dove::FindReferences"),
    ("editor.action.revealDefinition", "input::GoToDefinition"),
    ("editor.action.goToTypeDefinition", "dove::GoToTypeDefinition"),
    ("editor.action.goToImplementation", "dove::GoToImplementation"),
    ("editor.action.marker.nextInFiles", "dove::NextProblem"),
    ("editor.action.marker.prevInFiles", "dove::PreviousProblem"),
    ("editor.action.inlineSuggest.commit", "dove::AcceptInlineSuggestion"),
    ("editor.action.inlineSuggest.acceptNextWord", "dove::AcceptInlineSuggestionWord"),
    ("workbench.action.gotoSymbol", "dove::GoToSymbol"),
    ("workbench.action.showAllSymbols", "dove::GoToProjectSymbol"),
    ("workbench.action.gotoLine", "dove::GoToLine"),
    ("workbench.actions.view.problems", "dove::ShowProblems"),
    ("workbench.action.tasks.build", "dove::BuildProject"),
    ("workbench.action.debug.run", "dove::RunProject"),
    ("testing.runAll", "dove::TestProject"),
    ("git.commit", "dove::CommitStaged"),
    ("git.branch", "dove::NewBranch"),
    ("workbench.action.newWindow", "dove::NewWindow"),
    ("workbench.action.closeWindow", "dove::CloseWindow"),
];

/// Map a VS Code command ID to its Dove equivalent, if known.
pub fn map_vscode_command(command: &str) -> Option<&'static str> {
    VSCODE_COMMANDS.iter().find(|(vs, _)| *vs == command).map(|(_, dove)| *dove)
}

/// Convert VS Code key syntax (`"ctrl+k ctrl+s"`, `"meta+shift+p"`) into
/// Dove's canonical keystroke syntax (`"ctrl-k ctrl-s"`, `"shift-cmd-p"`).
///
/// Returns `None` for scan codes (`[Backquote]`), `oem_*`, or `numpad*` keys
/// that Dove does not name.
pub fn convert_vscode_keys(keys: &str) -> Option<String> {
    let strokes: Option<Vec<String>> = keys
        .split_whitespace()
        .map(|stroke| {
            if stroke == "+" {
                return Some("+".to_owned());
            }
            let (prefix, trailing_plus) = if let Some(rest) = stroke.strip_suffix("++") {
                if rest.is_empty() {
                    return None;
                }
                (rest, true)
            } else {
                (stroke, false)
            };
            let mut parts: Vec<String> = Vec::new();
            for raw_part in prefix.split('+') {
                let lower = raw_part.to_ascii_lowercase();
                if lower.is_empty() {
                    return None;
                }
                if lower.len() > 1 && (lower.starts_with('[') || lower.starts_with("oem") || lower.starts_with("numpad")) {
                    return None;
                }
                let mapped = match lower.as_str() {
                    "meta" | "cmd" | "win" => "cmd",
                    "escape" | "esc" => "escape",
                    "return" | "enter" => "enter",
                    "backspace" => "backspace",
                    "delete" | "del" => "delete",
                    "space" => "space",
                    "tab" => "tab",
                    "pageup" => "pageup",
                    "pagedown" => "pagedown",
                    "arrowup" | "up" => "up",
                    "arrowdown" | "down" => "down",
                    "arrowleft" | "left" => "left",
                    "arrowright" | "right" => "right",
                    other => other,
                };
                parts.push(mapped.to_owned());
            }
            if trailing_plus {
                parts.push("+".to_owned());
            }
            if parts.is_empty() {
                return None;
            }
            Some(parts.join("-"))
        })
        .collect();
    let joined = strokes.filter(|s| !s.is_empty())?.join(" ");
    // Validate with Dove's own keystroke parser so we never emit invalid chords.
    parse_sequence(&joined).ok()?;
    Some(joined)
}

/// Best-effort translation of a VS Code `when` clause into a Dove focus
/// context predicate. Unmapped VS Code-internal atoms are dropped so valid
/// predicates remain clean and parseable.
pub fn convert_vscode_when(when: &str) -> Option<String> {
    let trimmed = when.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Split top-level OR (`||`) branches, then AND (`&&`) terms within each branch.
    let mut or_branches: Vec<String> = Vec::new();
    for or_part in trimmed.split("||") {
        let mut and_terms: Vec<String> = Vec::new();
        for raw_term in or_part.split("&&") {
            let term = raw_term.trim().trim_matches(['(', ')']).trim();
            if term.is_empty() {
                continue;
            }
            if let Some(mapped) = map_vscode_when_atom(term)
                && !and_terms.contains(&mapped)
            {
                and_terms.push(mapped);
            }
        }
        if !and_terms.is_empty() {
            or_branches.push(and_terms.join(" && "));
        }
    }

    if or_branches.is_empty() {
        return None;
    }
    let expr = or_branches.join(" || ");
    KeyBindingContextPredicate::parse(&expr).ok()?;
    Some(expr)
}

fn map_vscode_when_atom(term: &str) -> Option<String> {
    let (negated, inner) = match term.strip_prefix('!') {
        Some(rest) => (true, rest.trim()),
        None => (false, term),
    };

    // Handle `vim.mode == 'Normal'` / `vim.mode != 'Insert'` comparisons.
    if let Some((lhs, rhs)) = inner.split_once("==") {
        let lhs = lhs.trim();
        let rhs = rhs.trim().trim_matches(['\'', '"']).to_ascii_lowercase();
        if lhs == "vim.mode" {
            let op = if negated { "!=" } else { "==" };
            return Some(format!("vim_mode {op} {rhs}"));
        }
        return None;
    }
    if let Some((lhs, rhs)) = inner.split_once("!=") {
        let lhs = lhs.trim();
        let rhs = rhs.trim().trim_matches(['\'', '"']).to_ascii_lowercase();
        if lhs == "vim.mode" {
            let op = if negated { "==" } else { "!=" };
            return Some(format!("vim_mode {op} {rhs}"));
        }
        return None;
    }

    // Special negated forms that map directly to positive Dove context keys.
    if negated && matches!(inner, "inputFocus" | "editorTextFocus") {
        return Some("not_editing".to_owned());
    }

    let mapped = match inner {
        "editorTextFocus" | "editorFocus" | "textInputFocus" => "Editor",
        "terminalFocus" => "Terminal",
        "explorerViewletFocus" | "filesExplorerFocus" | "sideBarFocus" => "ProjectPanel",
        "inQuickOpen" | "suggestWidgetVisible" | "listFocus" => "menu",
        "inlineSuggestionVisible" => "inline_suggestion",
        "vim.active" => "VimControl",
        "inDiffEditor" => "DoveChanges",
        _ => return None,
    };

    if negated { Some(format!("!{mapped}")) } else { Some(mapped.to_owned()) }
}

/// Import VS Code `keybindings.json` (JSONC array of `{ key, command, when, args }`)
/// into Dove [`KeymapSection`]s, preserving chords, `args`, `when` contexts,
/// and `-command` unbinds.
pub fn import_vscode_keybindings(jsonc_text: &str) -> KeymapImportReport {
    let Ok(Value::Array(entries)) = jsonc::parse_value(jsonc_text) else {
        return KeymapImportReport::default();
    };

    let mut report = KeymapImportReport::default();
    let mut doc = KeymapDocument::new();

    for entry in &entries {
        let (Some(raw_command), Some(raw_keys)) = (entry.get("command").and_then(Value::as_str), entry.get("key").and_then(Value::as_str))
        else {
            continue;
        };
        report.total_entries += 1;

        let Some(keys) = convert_vscode_keys(raw_keys) else {
            report.skipped += 1;
            continue;
        };
        let context = entry.get("when").and_then(Value::as_str).and_then(convert_vscode_when);

        if let Some(stripped) = raw_command.strip_prefix('-') {
            let Some(action) = map_vscode_command(stripped) else {
                report.skipped += 1;
                continue;
            };
            doc.unbind_key(context.as_deref(), &keys, Some(action));
            report.imported_unbinds += 1;
        } else {
            let Some(action) = map_vscode_command(raw_command) else {
                report.skipped += 1;
                continue;
            };
            let args = entry.get("args").filter(|v| !v.is_null()).cloned();
            let inv = match args {
                Some(a) => CommandInvocation::with_args(action, a),
                None => CommandInvocation::new(action),
            };
            doc.upsert_binding(context.as_deref(), &keys, inv);
            report.imported_bindings += 1;
        }
    }

    doc.prune_empty();
    report.sections = doc.sections;
    report
}

/// Zed action ID -> canonical Dove command ID mapping.
const ZED_ACTIONS: &[(&str, &str)] = &[
    ("workspace::Save", "dove::SaveFile"),
    ("workspace::SaveAll", "dove::SaveAll"),
    ("workspace::ActivatePaneLeft", "dove::FocusPaneLeft"),
    ("workspace::ActivatePaneRight", "dove::FocusPaneRight"),
    ("workspace::ActivatePaneUp", "dove::FocusPaneUp"),
    ("workspace::ActivatePaneDown", "dove::FocusPaneDown"),
    ("workspace::ToggleLeftDock", "dove::ToggleLeftDock"),
    ("workspace::ToggleRightDock", "dove::ToggleRightDock"),
    ("workspace::ToggleBottomDock", "dove::ToggleBottomPanel"),
    ("workspace::ToggleZoom", "dock::ToggleZoom"),
    ("workspace::SendKeystrokes", "vim::SendKeys"),
    ("workspace::NewTerminal", "dove::NewTerminal"),
    ("workspace::NewSearch", "dove::FindInFiles"),
    ("workspace::CloseWindow", "dove::CloseWindow"),
    ("editor::ToggleComments", "dove::ToggleComments"),
    ("editor::CopyPath", "dove::CopyPath"),
    ("editor::CopyRelativePath", "dove::CopyRelativePath"),
    ("editor::CopyFileLocation", "dove::CopyFileLocation"),
    ("editor::CopyPermalinkToLine", "dove::CopyFileLocation"),
    ("editor::SelectAll", "dove::SelectAll"),
    ("editor::Rename", "dove::RenameSymbol"),
    ("editor::ToggleCodeActions", "dove::QuickFix"),
    ("editor::FindAllReferences", "dove::FindReferences"),
    ("editor::GoToDefinition", "input::GoToDefinition"),
    ("editor::GoToTypeDefinition", "dove::GoToTypeDefinition"),
    ("editor::GoToImplementation", "dove::GoToImplementation"),
    ("editor::Format", "dove::FormatDocument"),
    ("editor::Indent", "vim::Indent"),
    ("editor::Outdent", "vim::Outdent"),
    ("editor::ToggleGitBlame", "dove::ToggleBlame"),
    ("editor::ToggleSelectedDiffHunks", "dove::PreviewHunk"),
    ("editor::AcceptEditPrediction", "dove::AcceptInlineSuggestion"),
    ("editor::AcceptPartialEditPrediction", "dove::AcceptInlineSuggestionWord"),
    ("editor::GoToDiagnostic", "dove::NextProblem"),
    ("editor::GoToPreviousDiagnostic", "dove::PreviousProblem"),
    ("file_finder::Toggle", "dove::FileFinder"),
    ("tab_switcher::Toggle", "dove::FileFinder"),
    ("projects::OpenRecent", "dove::OpenFolder"),
    ("diagnostics::Deploy", "dove::ShowProblems"),
    ("project_search::ToggleFocus", "dove::FindInFiles"),
    ("command_palette::Toggle", "dove::CommandList"),
    ("pane::DeploySearch", "dove::FindInFiles"),
    ("pane::ActivateNextItem", "dove::NextTab"),
    ("pane::ActivatePreviousItem", "dove::PreviousTab"),
    ("pane::CloseActiveItem", "dove::CloseFile"),
    ("pane::SplitRight", "dove::SplitRight"),
    ("pane::SplitDown", "dove::SplitDown"),
    ("outline::Toggle", "dove::ToggleOutline"),
    ("project_symbols::Toggle", "dove::GoToProjectSymbol"),
    ("git::ToggleStaged", "dove::StageHunk"),
    ("git::Restore", "dove::ResetHunk"),
    ("git::Diff", "dove::ToggleGitPanel"),
    ("git::Blame", "dove::ToggleBlame"),
    ("project_panel::ToggleFocus", "dove::FocusExplorer"),
    ("buffer_search::Deploy", "dove::FindInFile"),
    ("terminal_panel::ToggleFocus", "dove::ToggleTerminalDock"),
    ("agent::QuoteSelection", "dove::AskAgentAboutSelection"),
    ("assistant::QuoteSelection", "dove::AskAgentAboutSelection"),
    ("agent::InlineAssist", "dove::ChangeLines"),
    ("assistant::InlineAssist", "dove::ChangeLines"),
];

/// Map a Zed action name to its Dove equivalent, preserving `vim::*`, `dove::*`,
/// `task::*`, and `dock::*` namespaces directly.
pub fn map_zed_action(action: &str) -> Option<String> {
    if let Some((_, dove)) = ZED_ACTIONS.iter().find(|(zed, _)| *zed == action) {
        return Some((*dove).to_owned());
    }
    if action.starts_with("vim::") || action.starts_with("dove::") || action.starts_with("task::") || action.starts_with("dock::") {
        return Some(action.to_owned());
    }
    None
}

/// Import a Zed `keymap.json` (array-of-sections JSONC) into Dove
/// [`KeymapSection`]s, mapping Zed action names to Dove commands while
/// preserving `vim::*`, `task::*`, context predicates, chords, parameterized
/// actions, and unbinds.
pub fn import_zed_keymap(jsonc_text: &str) -> KeymapImportReport {
    let loaded = parse_keymap_jsonc(jsonc_text, BindingSource::User, None);
    if loaded.parse_error.is_some() {
        return KeymapImportReport::default();
    }

    let mut report = KeymapImportReport::default();
    let mut doc = KeymapDocument::new();

    for section in loaded.sections {
        let context = section.context.as_deref();

        for (raw_keys, action_opt) in section.unbind {
            report.total_entries += 1;
            let keys = parse_sequence(&raw_keys).map(|seq| format_sequence(&seq)).unwrap_or(raw_keys);
            match action_opt {
                None => {
                    doc.unbind_key(context, &keys, None);
                    report.imported_unbinds += 1;
                }
                Some(raw_action) => {
                    if let Some(mapped) = map_zed_action(&raw_action) {
                        doc.unbind_key(context, &keys, Some(&mapped));
                        report.imported_unbinds += 1;
                    } else {
                        report.skipped += 1;
                    }
                }
            }
        }

        for (raw_keys, rhs) in section.bindings {
            report.total_entries += 1;
            let keys = parse_sequence(&raw_keys).map(|seq| format_sequence(&seq)).unwrap_or(raw_keys);
            match rhs {
                None => {
                    doc.unbind_key(context, &keys, None);
                    report.imported_unbinds += 1;
                }
                Some(inv) => {
                    let Some(mapped_id) = map_zed_action(inv.id.as_str()) else {
                        report.skipped += 1;
                        continue;
                    };
                    let mapped_args = remap_zed_args(inv.id.as_str(), inv.args);
                    let mapped_inv = match mapped_args {
                        Some(args) => CommandInvocation::with_args(mapped_id, args),
                        None => CommandInvocation::new(mapped_id),
                    };
                    doc.upsert_binding(context, &keys, mapped_inv);
                    report.imported_bindings += 1;
                }
            }
        }
    }

    doc.prune_empty();
    report.sections = doc.sections;
    report
}

fn remap_zed_args(original_action: &str, args: Option<Value>) -> Option<Value> {
    let mut val = args?;
    if original_action == "task::Spawn"
        && let Some(obj) = val.as_object_mut()
        && let Some(task_name) = obj.remove("task_name")
        && !obj.contains_key("name")
    {
        obj.insert("name".to_owned(), task_name);
    }
    Some(val)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn converts_vscode_plus_key_and_rejects_malformed_pluses() {
        assert_eq!(convert_vscode_keys("+").as_deref(), Some("+"));
        assert_eq!(convert_vscode_keys("ctrl++").as_deref(), Some("ctrl-+"));
        assert_eq!(convert_vscode_keys("ctrl+shift++").as_deref(), Some("ctrl-shift-+"));
        assert_eq!(convert_vscode_keys("ctrl+k ctrl++").as_deref(), Some("ctrl-k ctrl-+"));
        assert_eq!(convert_vscode_keys("++"), None);
        assert_eq!(convert_vscode_keys("ctrl+"), None);
        assert_eq!(convert_vscode_keys("ctrl++a"), None);
    }

    #[test]
    fn imports_vscode_keybindings_with_unbinds_chords_and_when_clauses() {
        let src = r#"[
          // Comments and trailing commas work
          { "key": "ctrl+p", "command": "-workbench.action.quickOpen" },
          { "key": "ctrl+k ctrl+f", "command": "workbench.action.quickOpen" },
          { "key": "ctrl+/", "command": "editor.action.commentLine", "when": "editorTextFocus" },
          { "key": "ctrl+`", "command": "workbench.action.terminal.toggleTerminal", "when": "terminalFocus || editorFocus" },
          { "key": "alt+w", "command": "workbench.action.closeActiveEditor" },
          { "key": "ctrl+[Backquote]", "command": "workbench.action.terminal.new" },
          { "key": "ctrl+e", "command": "some.unknown.extension" },
          { "key": "space r", "command": "editor.action.rename", "when": "editorTextFocus && vim.mode == 'Normal'" },
        ]"#;

        let report = import_vscode_keybindings(src);
        assert_eq!(report.total_entries, 8);
        assert_eq!(report.imported_unbinds, 1);
        assert_eq!(report.imported_bindings, 5);
        assert_eq!(report.skipped, 2);

        let global = report.sections.iter().find(|s| s.context.is_none()).unwrap();
        assert_eq!(global.unbind.get("ctrl-p").and_then(Option::as_deref), Some("dove::FileFinder"));
        assert_eq!(global.bindings.get("ctrl-k ctrl-f").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::FileFinder")));
        assert_eq!(global.bindings.get("alt-w").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::CloseFile")));

        let editor = report.sections.iter().find(|s| s.context.as_deref() == Some("Editor")).unwrap();
        assert_eq!(editor.bindings.get("ctrl-/").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ToggleComments")));

        let term_or_ed = report.sections.iter().find(|s| s.context.as_deref() == Some("Terminal || Editor")).unwrap();
        assert_eq!(term_or_ed.bindings.get("ctrl-`").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ToggleTerminalDock")));

        let vim_normal = report.sections.iter().find(|s| s.context.as_deref() == Some("Editor && vim_mode == normal")).unwrap();
        assert_eq!(vim_normal.bindings.get("space r").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::RenameSymbol")));
    }

    #[test]
    fn imports_realistic_multi_section_zed_keymap() {
        let src = r#"[
          // Realistic Zed keymap with Vim chords, SendKeystrokes, and context predicates
          {
            "context": "Workspace",
            "bindings": {
              "ctrl-h": "workspace::ActivatePaneLeft",
              "ctrl-l": "workspace::ActivatePaneRight",
              "ctrl-k": "workspace::ActivatePaneUp",
              "ctrl-j": "workspace::ActivatePaneDown",
              "ctrl-b": "workspace::ToggleLeftDock",
              "ctrl-`": "terminal_panel::ToggleFocus",
            }
          },
          {
            "context": "Editor && vim_mode == normal",
            "bindings": {
              "space f f": "file_finder::Toggle",
              "space /": "pane::DeploySearch",
              "space c a": "editor::ToggleCodeActions",
              "space r n": "editor::Rename",
              "space g b": "editor::ToggleGitBlame",
              "space g h": "editor::ToggleSelectedDiffHunks",
              "space g s": "git::ToggleStaged",
              "space g r": "git::Restore",
              "space g d": "git::Diff",
              "space s o": "outline::Toggle",
              "space y g": ["workspace::SendKeystrokes", "m z g g V G y ` z"],
              "space t": ["task::Spawn", { "task_name": "test" }],
              "g r": "editor::FindAllReferences",
              "g c c": "editor::ToggleComments",
              "shift-l": "pane::ActivateNextItem",
              "shift-h": "pane::ActivatePreviousItem",
              "ctrl-s": "workspace::Save",
              "space a q": "agent::QuoteSelection",
              "space c p": "editor::CopyPath",
              "space c r": "editor::CopyRelativePath",
              "space c l": "editor::CopyFileLocation",
              "ctrl-a": "editor::SelectAll",
              "tab": "editor::AcceptEditPrediction",
              "alt-l": "editor::AcceptPartialEditPrediction",
              "ctrl-f": "buffer_search::Deploy",
              "ctrl-q": null,
            }
          },
          {
            "context": "VimControl && !menu",
            "bindings": {
              "j": ["vim::Down", { "display_lines": true }],
              "k": ["vim::Up", { "display_lines": true }],
              "space e": "project_panel::ToggleFocus",
            }
          },
          {
            "context": "ProjectPanel && not_editing",
            "bindings": {
              "q": "workspace::ToggleLeftDock",
              "x": "some_zed_only::UnmappedAction",
            }
          }
        ]"#;

        let report = import_zed_keymap(src);
        assert_eq!(report.sections.len(), 4);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.imported_unbinds, 1);
        assert!(report.imported_bindings >= 30);

        let normal = report.sections.iter().find(|s| s.context.as_deref() == Some("Editor && vim_mode == normal")).unwrap();
        assert_eq!(normal.bindings.get("space f f").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::FileFinder")));
        assert_eq!(
            normal.bindings.get("space y g").and_then(Option::as_ref),
            Some(&CommandInvocation::with_args("vim::SendKeys", json!("m z g g V G y ` z")))
        );
        assert_eq!(
            normal.bindings.get("space t").and_then(Option::as_ref),
            Some(&CommandInvocation::with_args("task::Spawn", json!({ "name": "test" })))
        );
        assert_eq!(normal.bindings.get("tab").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::AcceptInlineSuggestion")));
        assert_eq!(
            normal.bindings.get("alt-l").and_then(Option::as_ref),
            Some(&CommandInvocation::new("dove::AcceptInlineSuggestionWord"))
        );
        assert!(normal.bindings.get("ctrl-q").is_some_and(Option::is_none));

        let vim_ctrl = report.sections.iter().find(|s| s.context.as_deref() == Some("VimControl && !menu")).unwrap();
        assert_eq!(
            vim_ctrl.bindings.get("j").and_then(Option::as_ref),
            Some(&CommandInvocation::with_args("vim::Down", json!({ "display_lines": true })))
        );
        assert_eq!(vim_ctrl.bindings.get("space e").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::FocusExplorer")));

        let panel = report.sections.iter().find(|s| s.context.as_deref() == Some("ProjectPanel && not_editing")).unwrap();
        assert_eq!(panel.bindings.get("q").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ToggleLeftDock")));
        assert!(!panel.bindings.contains_key("x"));
    }
}
