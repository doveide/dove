//! Bridge between GPUI-free [`dove_commands`] (`CommandRegistry`, `KeymapDispatcher`)
//! and dove's GPUI `Action` layer.
//!
//! All GPUI action resolution and dispatch stay strictly inside `crates/dove`
//! while command metadata, aliases, search, and chorded keymap resolution live
//! in `dove-commands`.

use std::sync::OnceLock;

use anyhow::{Context as _, Result, anyhow};
use dove_commands::{
    BindingSource, CommandDescriptor, CommandGroup as CoreCommandGroup, CommandInvocation, CommandRegistry, KeyBindingEntry,
    KeymapDispatcher,
};
use dove_types::{CommandId, KeyBindingContextPredicate};
use gpui_kit::*;

use crate::{actions, theme::ThemeKey, types_compat};

/// GPUI global wrapper exposing the initialized [`CommandRegistry`].
pub struct GlobalCommandRegistry {
    pub registry: &'static CommandRegistry,
}

impl Global for GlobalCommandRegistry {}

/// Initialize the global [`CommandRegistry`] on GPUI's `App`.
pub fn init(cx: &mut App) {
    cx.set_global(GlobalCommandRegistry { registry: registry() });
}

/// Return the process-wide static [`CommandRegistry`] populated from
/// [`actions::commands`] and [`actions::default_bindings`].
pub fn registry() -> &'static CommandRegistry {
    static REGISTRY: OnceLock<CommandRegistry> = OnceLock::new();
    REGISTRY.get_or_init(build_registry)
}

/// Build a [`CommandRegistry`] populated from [`actions::commands`] and any
/// additional actions bound in [`actions::default_bindings`].
pub fn build_registry() -> CommandRegistry {
    let mut reg = CommandRegistry::new();

    let default_theme = ThemeKey::dark();
    for spec in actions::commands("shell", &default_theme, true, true) {
        let id = spec.action.name();
        let accepts_args = id == actions::SelectTheme(SharedString::default()).name();
        let works_without_project = actions::works_without_project(spec.action.as_ref());
        let mut desc =
            CommandDescriptor::new(id, spec.label.to_string(), map_group(spec.group)).works_without_project(works_without_project);
        if let Some(detail) = spec.detail {
            desc = desc.with_detail(detail.to_string());
        }
        if accepts_args {
            desc = desc.with_args();
        }
        // Only overwrite if not already registered (e.g. `SelectTheme` appears once per theme).
        if !reg.contains(&desc.id) {
            reg.register(desc);
        } else if accepts_args {
            reg.register(CommandDescriptor::new(id, "Select theme", CoreCommandGroup::View).with_args().works_without_project(true));
        }
    }

    let no_action_name = NoAction.name();
    for binding in actions::default_bindings() {
        let name = binding.action().name();
        if name == no_action_name || reg.contains(&CommandId::from(name)) {
            continue;
        }
        let title = humanize_action_name(name);
        let group = infer_group_for_action(name);
        let mut desc = CommandDescriptor::new(name, title, group).works_without_project(actions::works_without_project(binding.action()));
        if let Some(pred) = binding.predicate() {
            desc = desc.with_default_context(pred.to_string());
        }
        reg.register(desc);
    }

    // Built-in Vim commands (used directly in `keymap.jsonc`, `vim.map`, and JSON Schema autocomplete).
    let vim_commands: &[(&str, &str, bool)] = &[
        ("vim::NormalBefore", "Vim: return to normal mode", false),
        ("vim::Indent", "Vim: indent lines", false),
        ("vim::Outdent", "Vim: outdent lines", false),
        ("vim::SendKeys", "Vim: send keystrokes", true),
        ("vim::Operator", "Vim: custom operator", true),
        ("vim::Visual", "Vim: visual mode", false),
        ("vim::VisualLine", "Vim: visual line mode", false),
        ("vim::VisualBlock", "Vim: visual block mode", false),
        ("vim::InsertBefore", "Vim: insert before cursor", false),
        ("vim::InsertAfter", "Vim: insert after cursor", false),
        ("vim::Undo", "Vim: undo", false),
        ("vim::Redo", "Vim: redo", false),
        ("vim::Yank", "Vim: yank", false),
        ("vim::Paste", "Vim: paste", false),
    ];
    for &(id, title, accepts_args) in vim_commands {
        let mut desc = CommandDescriptor::new(id, title, CoreCommandGroup::Vim).with_default_context("Editor");
        if accepts_args {
            desc = desc.with_args();
        }
        reg.register(desc);
    }
    reg.register_alias("workspace::SendKeystrokes", "vim::SendKeys");

    // Declarative tasks (`tasks.jsonc` / `.dove/tasks.jsonc`) commands.
    reg.register(
        CommandDescriptor::new("task::Spawn", "Task: spawn", CoreCommandGroup::Task)
            .with_detail("run a declarative task by label from tasks.jsonc")
            .with_args()
            .works_without_project(true),
    );
    reg.register(
        CommandDescriptor::new("task::Rerun", "Task: rerun last task", CoreCommandGroup::Task)
            .with_detail("rerun the last spawned declarative task")
            .works_without_project(true),
    );

    // Preserve backwards compatibility for keybindings referencing `dove::ToggleLineComment`.
    reg.register_alias("dove::ToggleLineComment", "dove::ToggleComments");

    reg
}

/// Build a GPUI-free [`KeymapDispatcher`] populated from [`actions::default_bindings`],
/// plus optional preset bindings and user `keymap.jsonc` entries.
pub fn build_keymap_dispatcher(preset_bindings: &[KeyBinding], user_entries: &[KeyBindingEntry]) -> KeymapDispatcher {
    let mut dispatcher = KeymapDispatcher::new();
    let no_action_name = NoAction.name();

    let push_gpui = |dispatcher: &mut KeymapDispatcher, bindings: &[KeyBinding], source: BindingSource| {
        for binding in bindings {
            let keys: Vec<dove_types::Keystroke> =
                binding.keystrokes().iter().map(|k| types_compat::keystroke_from_gpui(k.as_keystroke())).collect();
            if keys.is_empty() {
                continue;
            }
            let action_name = binding.action().name();
            let context = match binding.predicate() {
                Some(pred) => {
                    let expr = pred.to_string();
                    match KeyBindingContextPredicate::parse(&expr) {
                        Ok(parsed) => Some(parsed),
                        Err(err) => {
                            log::warn!("skipping binding for {action_name} with unparseable context predicate {expr:?}: {err}");
                            continue;
                        }
                    }
                }
                None => None,
            };
            let entry = if action_name == no_action_name {
                KeyBindingEntry::unbind(keys, context, source)
            } else {
                KeyBindingEntry::bind(keys, CommandInvocation::new(action_name), context, source)
            };
            dispatcher.add_binding(entry);
        }
    };

    push_gpui(&mut dispatcher, &actions::default_bindings(), BindingSource::Default);
    push_gpui(&mut dispatcher, preset_bindings, BindingSource::Preset);
    dispatcher.extend_bindings(user_entries.iter().cloned());
    dispatcher
}

/// Build a GPUI-free [`KeymapDispatcher`] populated from [`actions::default_bindings`].
pub fn default_keymap_dispatcher() -> KeymapDispatcher {
    build_keymap_dispatcher(&[], &[])
}

/// All registered canonical command IDs (sorted), for settings JSON Schema
/// dynamic enums (`DynamicEnums.actions`) and command completion.
pub fn command_ids() -> Vec<String> {
    registry().command_ids()
}

/// Resolve a [`CommandInvocation`] (including aliases and parameterized actions
/// like `dove::SelectTheme`) into a boxed GPUI [`Action`].
pub fn resolve_action(invocation: &CommandInvocation, cx: &App) -> Result<Box<dyn Action>> {
    let resolved_id = registry().resolve_id(&invocation.id);
    if resolved_id.as_str() == actions::SelectTheme(SharedString::default()).name() {
        let theme_name = invocation
            .args
            .as_ref()
            .and_then(|v| {
                v.as_str()
                    .or_else(|| v.get("theme").and_then(serde_json::Value::as_str))
                    .or_else(|| v.get("name").and_then(serde_json::Value::as_str))
            })
            .ok_or_else(|| anyhow!("dove::SelectTheme requires a theme name argument"))?;
        return Ok(Box::new(actions::SelectTheme(SharedString::from(theme_name.to_owned()))));
    }
    if resolved_id.as_str() == actions::Spawn(SharedString::default()).name() {
        let task_name = invocation
            .args
            .as_ref()
            .and_then(extract_task_spawn_name)
            .ok_or_else(|| anyhow!("task::Spawn requires a task name (`\"label\"` or `{{\"name\": \"label\"}}`)"))?;
        return Ok(Box::new(actions::Spawn(SharedString::from(task_name.to_owned()))));
    }
    cx.build_action(resolved_id.as_str(), invocation.args.clone()).map_err(|err| anyhow!("could not build action {}: {err}", resolved_id))
}

/// Extract the task name from a `task::Spawn` JSON argument (`"test"`,
/// `{ "name": "test" }`, or `{ "label": "test" }`).
pub fn extract_task_spawn_name(args: &serde_json::Value) -> Option<&str> {
    args.as_str()
        .or_else(|| args.get("name").and_then(serde_json::Value::as_str))
        .or_else(|| args.get("label").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolve and dispatch a [`CommandInvocation`] onto `window`, falling back
/// to headless execution in [`CommandRegistry`] when no GPUI action exists.
pub fn dispatch_invocation(invocation: &CommandInvocation, window: &mut Window, cx: &mut App) -> Result<()> {
    match resolve_action(invocation, cx) {
        Ok(action) => {
            window.dispatch_action(action, cx);
            Ok(())
        }
        Err(gpui_err) => match registry().execute(invocation) {
            Ok(_) => Ok(()),
            Err(_) => Err(gpui_err).with_context(|| format!("dispatching command {}", invocation.id)),
        },
    }
}

fn map_group(group: actions::CommandGroup) -> CoreCommandGroup {
    match group {
        actions::CommandGroup::Blocks => CoreCommandGroup::Blocks,
        actions::CommandGroup::Agents => CoreCommandGroup::Agents,
        actions::CommandGroup::View => CoreCommandGroup::View,
        actions::CommandGroup::Git => CoreCommandGroup::Git,
        actions::CommandGroup::File => CoreCommandGroup::File,
        actions::CommandGroup::Build => CoreCommandGroup::Build,
    }
}

fn infer_group_for_action(name: &str) -> CoreCommandGroup {
    if name.starts_with("dock::") {
        CoreCommandGroup::Blocks
    } else if name.starts_with("input::") || name.contains("Editor") || name.contains("Symbol") || name.contains("QuickFix") {
        CoreCommandGroup::Editor
    } else if name.contains("Git") || name.contains("Commit") || name.contains("Branch") {
        CoreCommandGroup::Git
    } else if name.contains("Build") || name.contains("Test") || name.contains("Debug") || name.contains("Problem") {
        CoreCommandGroup::Build
    } else if name.contains("Agent") || name.contains("Request") || name.contains("Task") || name.contains("Flow") {
        CoreCommandGroup::Agents
    } else if name.contains("File") || name.contains("Folder") || name.contains("Path") {
        CoreCommandGroup::File
    } else {
        CoreCommandGroup::View
    }
}

fn humanize_action_name(name: &str) -> String {
    let leaf = name.rsplit("::").next().unwrap_or(name);
    let mut out = String::with_capacity(leaf.len() + 4);
    for (idx, ch) in leaf.chars().enumerate() {
        if idx > 0 && ch.is_ascii_uppercase() {
            out.push(' ');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn registry_contains_palette_and_bound_actions() {
        let reg = registry();
        assert!(reg.len() >= 80, "expected full dove command set, got {}", reg.len());
        assert!(reg.contains(&CommandId::from("dove::OpenSettings")));
        assert!(reg.contains(&CommandId::from("dove::CommandPalette")));
        assert!(reg.contains(&CommandId::from("dove::SelectTheme")));
        assert!(reg.contains(&CommandId::from("dock::ClosePanel")));

        let theme = reg.get(&CommandId::from("dove::SelectTheme")).unwrap();
        assert!(theme.accepts_args);
        assert!(theme.works_without_project);

        let ids = command_ids();
        assert!(ids.binary_search(&"dove::OpenSettings".to_string()).is_ok());
    }

    #[test]
    fn issue_19_named_commands_are_in_registry_palette_and_keymap_schema() {
        let required = [
            "dove::ToggleComments",
            "dove::RenameSymbol",
            "dove::StageHunk",
            "dove::ResetHunk",
            "dove::PreviewHunk",
            "dove::ToggleBlame",
            "dove::ToggleBookmark",
            "dove::NextBookmark",
            "dove::PreviousBookmark",
            "dove::ListBookmarks",
            "dove::FocusPaneLeft",
            "dove::FocusPaneRight",
            "dove::FocusPaneUp",
            "dove::FocusPaneDown",
            "dove::NextTab",
            "dove::PreviousTab",
            "dove::CopyFileLocation",
            "dove::SelectAll",
            "dove::ToggleOutline",
            "dove::FocusExplorer",
            "dove::FindInFile",
            "dove::AcceptInlineSuggestion",
            "dove::AcceptInlineSuggestionWord",
            "dove::ToggleLeftDock",
            "dove::ToggleRightDock",
        ];

        let reg = registry();
        let palette_names: Vec<&'static str> =
            actions::commands("shell", &ThemeKey::dark(), true, true).into_iter().map(|spec| spec.action.name()).collect();
        let schema = crate::pages::settings::json::keymap_schema();
        let schema_cmds = schema["$defs"]["commandId"]["enum"].as_array().unwrap();

        for id in required {
            assert!(reg.contains(&CommandId::from(id)), "{id} missing from CommandRegistry");
            assert!(palette_names.contains(&id), "{id} missing from actions::commands palette list");
            assert!(schema_cmds.iter().any(|v| v == id), "{id} missing from keymap.jsonc JSON Schema");
        }

        // Compatibility alias for existing `dove::ToggleLineComment` bindings.
        assert_eq!(reg.resolve_id(&CommandId::from("dove::ToggleLineComment")).as_str(), "dove::ToggleComments");
        assert!(reg.get(&CommandId::from("dove::ToggleLineComment")).is_some());
    }

    #[test]
    fn default_keymap_dispatcher_matches_core_bindings_and_terminal_unbinds() {
        let mut dispatcher = default_keymap_dispatcher();
        assert!(!dispatcher.is_empty());

        let mut root = dove_types::KeyContext::new();
        root.add("Root");
        let mut ws = dove_types::KeyContext::new();
        ws.add("DoveWorkspace");
        let mut file = dove_types::KeyContext::new();
        file.add(actions::FILE_CONTEXT);
        let mut terminal = dove_types::KeyContext::new();
        terminal.add("Terminal");

        let file_stack = vec![root.clone(), ws.clone(), file];
        let term_stack = vec![root, ws, terminal];

        // Ctrl+G goes to line in a file, but is explicitly unbound in Terminal.
        let ctrl_g = dove_types::Keystroke::parse("ctrl-g").unwrap();
        assert_eq!(
            dispatcher.dispatch_keystroke(ctrl_g.clone(), &file_stack),
            dove_commands::DispatchResult::Matched(CommandInvocation::new("dove::GoToLine"))
        );
        assert_eq!(dispatcher.dispatch_keystroke(ctrl_g, &term_stack), dove_commands::DispatchResult::Unmatched);
    }

    #[test]
    fn task_commands_are_in_registry_keymap_schema_and_dispatch_both_arg_forms() {
        let reg = registry();
        let schema = crate::pages::settings::json::keymap_schema();
        let schema_cmds = schema["$defs"]["commandId"]["enum"].as_array().unwrap();

        for id in ["task::Spawn", "task::Rerun", "dove::EditTasks", "dove::EditProjectTasks"] {
            assert!(reg.contains(&CommandId::from(id)), "{id} missing from CommandRegistry");
            assert!(schema_cmds.iter().any(|v| v == id), "{id} missing from keymap.jsonc JSON Schema");
        }
        assert!(reg.get(&CommandId::from("task::Spawn")).unwrap().accepts_args);
        assert!(reg.get(&CommandId::from("task::Rerun")).unwrap().works_without_project);

        // Parse both `["task::Spawn", { "name": "lazygit" }]` and `["task::Spawn", "test"]` + `"task::Rerun"`
        // through `keymap.jsonc` and dispatch via `KeymapDispatcher`!
        let keymap_src = r#"[
          {
            "context": "Workspace",
            "bindings": {
              "space g": ["task::Spawn", { "name": "lazygit" }],
              "space t": ["task::Spawn", "test"],
              "space r": "task::Rerun"
            }
          }
        ]"#;
        let parsed = dove_commands::parse_keymap_jsonc(keymap_src, BindingSource::User, Some(reg));
        assert!(parsed.parse_error.is_none());
        assert!(parsed.diagnostics.is_empty(), "diags: {:?}", parsed.diagnostics);

        let mut dispatcher = build_keymap_dispatcher(&[], &parsed.entries);
        let mut ws = dove_types::KeyContext::new();
        ws.add("Workspace");
        let stack = vec![ws];

        let space = dove_types::Keystroke::parse("space").unwrap();
        let g = dove_types::Keystroke::parse("g").unwrap();
        let t = dove_types::Keystroke::parse("t").unwrap();
        let r = dove_types::Keystroke::parse("r").unwrap();

        assert!(matches!(dispatcher.dispatch_keystroke(space.clone(), &stack), dove_commands::DispatchResult::Pending(_)));
        let hit_g = dispatcher.dispatch_keystroke(g, &stack);
        let dove_commands::DispatchResult::Matched(inv_g) = hit_g else {
            panic!("expected Matched for space g, got {hit_g:?}");
        };
        assert_eq!(inv_g.id.as_str(), "task::Spawn");
        assert_eq!(extract_task_spawn_name(inv_g.args.as_ref().unwrap()), Some("lazygit"));

        assert!(matches!(dispatcher.dispatch_keystroke(space.clone(), &stack), dove_commands::DispatchResult::Pending(_)));
        let hit_t = dispatcher.dispatch_keystroke(t, &stack);
        let dove_commands::DispatchResult::Matched(inv_t) = hit_t else {
            panic!("expected Matched for space t, got {hit_t:?}");
        };
        assert_eq!(inv_t.id.as_str(), "task::Spawn");
        assert_eq!(extract_task_spawn_name(inv_t.args.as_ref().unwrap()), Some("test"));

        assert!(matches!(dispatcher.dispatch_keystroke(space, &stack), dove_commands::DispatchResult::Pending(_)));
        assert_eq!(dispatcher.dispatch_keystroke(r, &stack), dove_commands::DispatchResult::Matched(CommandInvocation::new("task::Rerun")));
    }
}
