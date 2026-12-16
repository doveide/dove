//! What Settings › AI and models, Agents and Tools and MCP servers keep,
//! read by the rest of dove: starred models, this month's spend and the
//! monthly budget, which providers are connected, and in-memory refresh hooks
//! when unified `settings.jsonc` agent settings change.
//!
//! All agent and Flock settings live directly in `settings.jsonc` via
//! `dove-config` (single source of truth shared by GUI Dove and the `flock`
//! CLI). Legacy `agent/config.json` files are migrated once on startup (with
//! a `.bak` backup copy) via `dove_config::agent::migrate_legacy_agent_config`.

pub mod binary;
pub mod budget;
pub mod dialog;
pub mod embedded;
pub mod mcp;
pub mod mcp_share;
pub mod models;
pub mod picker;
pub mod providers;
pub mod queue;
pub mod sheet;
pub mod ui;

use std::{path::Path, sync::Arc};

use gpui_kit::*;
use serde_json::json;

use crate::{
    settings::store::{self, Scope},
    tasks,
};

pub use budget::{BudgetAction, budget_action, budget_reached, refresh_spend};

/// Registry ids (unified with `dove_config::agent::keys`).
pub mod ids {
    pub const STARRED: &str = "ai.starred_models";
    pub const EFFORT: &str = dove_config::agent::keys::EFFORT;
    pub const NEVER_SEND: &str = dove_config::agent::keys::NEVER_SEND;
    pub const FILE_LIST: &str = dove_config::agent::keys::FILE_LIST;
    /// Per provider, a monthly budget of its own ("Budget for OpenRouter").
    pub const PROVIDER_BUDGETS: &str = "ai.provider_budgets";
    pub const APPROVAL_MODE: &str = dove_config::agent::keys::APPROVAL_MODE;
    pub const ALLOW_EDIT: &str = dove_config::agent::keys::ALLOW_EDIT;
    pub const ALLOW_RUN: &str = dove_config::agent::keys::ALLOW_RUN;
    pub const ALLOW_DELETE: &str = dove_config::agent::keys::ALLOW_DELETE;
    pub const ALLOW_INTERNET: &str = dove_config::agent::keys::ALLOW_INTERNET;
    pub const ALLOW_PUSH: &str = dove_config::agent::keys::ALLOW_PUSH;
    pub const ALLOWED_COMMANDS: &str = dove_config::agent::keys::ALLOWED_COMMANDS;
    pub const COMPACT: &str = dove_config::agent::keys::COMPACT;
    pub const ISOLATION_MERGE: &str = dove_config::agent::keys::ISOLATION_MERGE;
    pub const TOOLS_READ: &str = dove_config::agent::keys::TOOLS_READ;
    pub const TOOLS_CHANGE: &str = dove_config::agent::keys::TOOLS_CHANGE;
    pub const BROWSER: &str = dove_config::agent::keys::BROWSER;
    /// Role model selectors (`ai.roles`).
    pub const ROLES: &str = dove_config::agent::keys::ROLES;
    /// The model of the suggestion while typing (`ai.model.suggestions`).
    pub const SUGGESTIONS_MODEL: &str = dove_config::agent::keys::SUGGESTIONS_MODEL;
    /// The model naming tasks and writing commit messages (`ai.model.titles`).
    pub const TITLES_MODEL: &str = dove_config::agent::keys::TITLES_MODEL;
    pub const ROUTING: &str = dove_config::agent::keys::ROUTING;
    pub const LEAD_EFFORT: &str = dove_config::agent::keys::LEAD_EFFORT;
    pub const HEADS_UP: &str = dove_config::agent::keys::HEADS_UP;
    /// Providers disconnected with their key kept.
    pub const DISCONNECTED: &str = "ai.disconnected";
    /// Providers whose key is only in the environment, connected.
    pub const ENV_CONNECTED: &str = "ai.env_connected";
    /// Per provider, the models pickers show (`None`: all).
    pub const SHOWN: &str = "ai.shown_models";
    /// "Warn me when context reaches", in percent.
    pub const CONTEXT_WARNING: &str = "agents.context_warning";
    pub const TASKS_AT_ONCE: &str = "agents.tasks_at_once";
    /// Reopened tasks that were cut off go on by themselves.
    pub const RESUME: &str = "agents.resume_interrupted";
    /// Agents get the binary analysis tools (Settings › Binary analysis).
    pub const BINARY_AGENT_TOOLS: &str = "binary.agent_tools";
    pub const BINARY_READ: &str = "binary.allow.read";
    pub const BINARY_CHANGE: &str = "binary.allow.change";
    pub const BINARY_EMULATE: &str = "binary.allow.emulate";
    pub const BINARY_DEBUG: &str = "binary.allow.debug";
    pub const BINARY_LIBRARIES: &str = "binary.allow.libraries";
    pub const BINARY_WRITE: &str = "binary.allow.write";
    /// Analysis worker processes per binary analysis server.
    pub const BINARY_WORKERS: &str = "binary.workers";
    /// Each worker's memory limit in MiB; 0: chosen for this computer.
    pub const BINARY_WORKER_MEMORY: &str = "binary.worker_memory_mb";
    /// Where symbol files are found (`_NT_SYMBOL_PATH` syntax); empty: the
    /// environment's.
    pub const BINARY_SYMBOL_PATH: &str = "binary.symbol_path";
    pub const BINARY_SHOW_TAB: &str = "binary.show_tab";
    pub const BINARY_ANALYZE_ON_OPEN: &str = "binary.analyze_on_open";
    pub const BINARY_KEEP_IN: &str = "binary.keep_in";
    pub const BINARY_DEBUG_TARGETS: &str = "binary.debug_targets";
}

/// How full a task's context is when it warns: "Context almost full" and
/// its ring turns yellow (Settings › Agents › Warn me when context reaches).
pub fn context_warning() -> f32 {
    store::get::<u32>(ids::CONTEXT_WARNING, None).clamp(10, 100) as f32 / 100.
}

/// Whether reopened tasks that were cut off go on by themselves.
pub fn resumes_interrupted() -> bool {
    store::get(ids::RESUME, None)
}

/// The provider or server dialog over `window`, when one is open there. The
/// workspace draws it, once per frame, wherever it was opened from.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    dialog::overlay(window, cx).or_else(|| mcp::overlay(window, cx))
}

/// Esc on the settings page: close what these pages have open (a model
/// picker, a menu, a dialog, a key being changed, a sign-in); `false` when
/// nothing was.
pub fn dismiss(cx: &mut App) -> bool {
    if picker::close(true, cx) {
        return true;
    }
    if providers::menu_open(cx) {
        providers::close_menu(cx);
        return true;
    }
    if dialog::escape(cx) || mcp::close(cx) {
        return true;
    }
    providers::cancel_key_edit(cx) || mcp::cancel_sign_in(cx) || embedded::escape(cx)
}

/// Once per launch: migrate any legacy `agent/config.json` cleanly into
/// `settings.jsonc` (keeping a `.bak` backup copy) and refresh spend/roles.
pub fn init(cx: &mut App) {
    #[derive(Default)]
    struct Started;
    impl Global for Started {}
    if cx.has_global::<Started>() {
        return;
    }
    cx.set_global(Started);
    if let Some(dir) = dove_agents::native::agent_dir() {
        match dove_config::agent::migrate_legacy_agent_config(&dir) {
            Ok(true) => store::reload(cx),
            Ok(false) => {}
            Err(err) => log::warn!("migrating legacy agent/config.json: {err:#}"),
        }
    }
    binary::configure_engine(cx);
    binary::register_agent_servers(cx);
    refresh_agent_state(cx);
    refresh_spend(cx);
}

/// Lightweight in-memory refresh after an agent/role/approval setting changes
/// in `settings.jsonc` (no dual-write bridge; `dove-agent` reads the same
/// `settings.jsonc` directly).
pub fn refresh_agent_state(cx: &mut App) {
    models::reload_roles(cx);
    tasks::reload_default_permission(cx);
}

/// The starred models (`provider/id`), in the order they were starred.
pub fn starred(_: &App) -> Vec<String> {
    store::get(ids::STARRED, None)
}

pub fn is_starred(model: &str) -> bool {
    store::get::<Vec<String>>(ids::STARRED, None).iter().any(|starred| starred == model)
}

/// Star `model`, or unstar it when it is starred.
pub fn toggle_star(model: &str, cx: &mut App) {
    // Mutate only the user's own stored list so CLI `--config` overlays never leak to disk.
    let mut starred: Vec<String> =
        store::own(ids::STARRED, &Scope::User).and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
    match starred.iter().position(|known| known == model) {
        Some(at) => {
            starred.remove(at);
        }
        None => starred.push(model.to_owned()),
    }
    store::set(ids::STARRED, &Scope::User, Some(json!(starred)), cx);
}

/// Start new tasks in Ask or Always allow (`agents.approval_mode`).
pub fn set_new_task_permission(permission: tasks::Permission, cx: &mut App) {
    let mode = match permission {
        tasks::Permission::Ask => dove_agent::ApprovalMode::Write,
        tasks::Permission::AlwaysAllow => dove_agent::ApprovalMode::Yolo,
    };
    store::set(ids::APPROVAL_MODE, &Scope::User, Some(json!(mode.name())), cx);
}

/// Tool servers that are on, and the built-in Browser when it is.
pub fn tool_servers_on(cx: &App) -> usize {
    let browser = usize::from(store::get::<bool>(ids::BROWSER, None));
    cx.try_global::<ToolServers>().map_or(0, |servers| servers.on) + browser
}

/// How many configured MCP servers are on, as last counted.
#[derive(Default)]
pub struct ToolServers {
    pub on: usize,
}

impl Global for ToolServers {}

/// Count the MCP servers that are on for the project at `root` again.
pub fn count_tool_servers(root: Option<Arc<Path>>, cx: &mut App) {
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let counted = cx.background_executor().spawn(async move {
        let cwd = root.as_deref().map_or_else(|| dir.clone(), Path::to_path_buf);
        dove_agent::load_mcp_configs(&cwd, &dir).iter().filter(|config| config.enabled).count()
    });
    cx.spawn(async move |cx| {
        let on = counted.await;
        cx.update(|cx| cx.set_global(ToolServers { on }));
    })
    .detach();
}

/// Whether `provider` runs on this computer (a local engine: Ollama, LM
/// Studio, llama.cpp, vLLM: its API is on this machine, or it needs no
/// credential and no server at all, like Apple's on-device model), so it
/// costs nothing. A gateway proxy on this machine (LiteLLM) still bills its
/// upstream, so it is not local; nor is a cloud API that signs in without
/// a key of its own (Amazon Bedrock Mantle).
pub fn is_local_provider(provider: &str) -> bool {
    if matches!(provider, "ollama" | "lmstudio" | "lm-studio" | "llamacpp" | "llama.cpp" | "vllm" | "local") {
        return true;
    }
    !ui::is_gateway(provider)
        && dove_llm::catalog::spec::providers().get(provider).is_some_and(|spec| match spec.base_url.as_deref() {
            Some(url) => matches!(&*providers::host_of(url), "localhost" | "127.0.0.1"),
            None => spec.allows_missing_api_key,
        })
}

/// What an AI action says when the file it would send is held back.
pub const NEVER_SENT: &str = "This file is in \"Never send these files\" (Settings › AI and models), so AI doesn't see it.";
/// What stands in for a file's text that is held back from AI.
pub const LEFT_OUT: &str = "(left out: this file is in \"Never send these files\")";

/// Whether `path` matches Settings › AI and models › Never send these
/// files, so no AI action sends its text. `root` is the project it is in;
/// without one, a pattern with a slash matches from any folder on the path.
pub fn never_send(root: Option<&Path>, path: &Path) -> bool {
    never_send_in(&crate::settings::store::get::<Vec<String>>(ids::NEVER_SEND, None), root, path)
}

fn never_send_in(patterns: &[String], root: Option<&Path>, path: &Path) -> bool {
    if let Some(relative) = root.and_then(|root| path.strip_prefix(root).ok()) {
        return dove_agent::privacy::matches(patterns, &relative.to_string_lossy().replace('\\', "/"), false);
    }
    let text = path.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = text.split('/').filter(|part| !part.is_empty()).collect();
    (0..parts.len()).any(|start| dove_agent::privacy::matches(patterns, &parts[start..].join("/"), false))
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn engines_on_this_computer_are_local_but_a_local_gateway_is_not() {
        for local in ["ollama", "lm-studio", "llama.cpp", "vllm"] {
            assert!(is_local_provider(local), "{local} runs here");
        }
        for remote in ["anthropic", "openrouter", "litellm", "ollama-cloud"] {
            assert!(!is_local_provider(remote), "{remote} is billed elsewhere");
        }
    }

    #[test]
    fn an_older_doves_ask_still_asks_before_edits() {
        use dove_agent::{ApprovalMode, ApprovalPolicy, Tier, ToolTier, approval::Decision, permissions::Rules};
        let config = json!({"approvals": {"mode": "ask"}, "thinking": "medium"});
        let translated = dove_config::agent::translate_legacy_agent_config(&config);
        assert_eq!(translated.get(ids::ALLOW_EDIT), Some(&json!("ask")));
        let mut policy = ApprovalPolicy::new(ApprovalMode::AlwaysAsk);
        policy.rules = Rules::from_resolved_map(&translated);
        policy.set_session_mode(Some(ApprovalMode::Write));
        let edit = ToolTier { tier: Tier::Write, override_reason: None };
        assert_eq!(policy.decide("edit", &edit), Decision::Prompt { reason: None });
    }

    /// A cloud API that needs no key of its own is billed, not local.
    #[test]
    fn a_keyless_cloud_api_is_not_local() {
        assert!(!is_local_provider("bedrock-mantle"), "Bedrock Mantle runs on AWS");
        assert!(is_local_provider("apple"), "Apple's on-device model");
    }

    #[test]
    fn never_send_matches_in_the_project_and_anywhere_on_a_path() {
        let patterns: Vec<String> = [".env", "config/prod.json"].iter().map(|pattern| (*pattern).to_owned()).collect();
        let root = Path::new("/work/app");
        assert!(never_send_in(&patterns, Some(root), Path::new("/work/app/.env")));
        assert!(never_send_in(&patterns, Some(root), Path::new("/work/app/config/prod.json")));
        assert!(!never_send_in(&patterns, Some(root), Path::new("/work/app/web/config/prod.json")));
        assert!(!never_send_in(&patterns, Some(root), Path::new("/work/app/src/main.rs")));
        // No project known: held back wherever it could be the project's.
        assert!(never_send_in(&patterns, None, Path::new("/elsewhere/web/config/prod.json")));
        assert!(never_send_in(&patterns, None, Path::new("deploy/.env")));
        assert!(!never_send_in(&patterns, None, Path::new("/elsewhere/.env.example")));
    }
}
