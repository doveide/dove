//! What Settings › AI and models, Agents and Tools and MCP servers keep,
//! read by the rest of dove: starred models, this month's spend and the
//! monthly budget, which providers are connected, and the agent runtime's
//! own config kept in step with the settings.
//!
//! The settings live in the registry (`settings.json`, ids below). Those the
//! agent runtime acts on (what agents may do, allowed commands, tool
//! approvals, files never sent, the file list, effort, compaction) are also
//! written to its `config.json`, where every running session picks them up
//! on its next call ([`sync_agent_config`]): on every change of one of them,
//! and at start, when values an older dove kept only in `config.json` are
//! taken over first.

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
use serde_json::{Value, json};

use crate::{
    settings::store::{self, Scope},
    tasks,
};

pub use budget::{BudgetAction, budget_action, budget_reached, refresh_spend};

/// Registry ids.
pub mod ids {
    pub const STARRED: &str = "ai.starred_models";
    pub const EFFORT: &str = "ai.effort";
    pub const NEVER_SEND: &str = "ai.never_send";
    pub const FILE_LIST: &str = "ai.send_file_list";
    /// Per provider, a monthly budget of its own ("Budget for OpenRouter").
    pub const PROVIDER_BUDGETS: &str = "ai.provider_budgets";
    pub const ALLOW_EDIT: &str = "agents.allow.edit";
    pub const ALLOW_RUN: &str = "agents.allow.run";
    pub const ALLOW_DELETE: &str = "agents.allow.delete";
    pub const ALLOW_INTERNET: &str = "agents.allow.internet";
    pub const ALLOW_PUSH: &str = "agents.allow.push";
    pub const ALLOWED_COMMANDS: &str = "agents.allowed_commands";
    pub const COMPACT: &str = "agents.compact";
    pub const TOOLS_READ: &str = "tools.read";
    pub const TOOLS_CHANGE: &str = "tools.change";
    pub const BROWSER: &str = "tools.browser";
    /// The model of the suggestion while typing (`roles.suggestions`).
    pub const SUGGESTIONS_MODEL: &str = "ai.model.suggestions";
    /// The model naming tasks and writing commit messages (`roles.titles`).
    pub const TITLES_MODEL: &str = "ai.model.titles";
    pub const ROUTING: &str = "ai.routing";
    pub const LEAD_EFFORT: &str = "ai.lead_effort";
    pub const HEADS_UP: &str = "ai.computer_heads_up";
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

/// A setting the agent runtime acts on: its registry id and where it goes
/// in `config.json`.
struct Synced {
    id: &'static str,
    path: &'static [&'static str],
    /// The registry's value as the config's (None: remove the key).
    to_config: fn(&Value) -> Option<Value>,
    /// The config's value as the registry's, when it is one of its values.
    from_config: fn(&Value) -> Option<Value>,
}

fn same(value: &Value) -> Option<Value> {
    (!value.is_null()).then(|| value.clone())
}

fn policy_of(value: &Value) -> Option<Value> {
    value.as_str().filter(|policy| matches!(*policy, "allow" | "ask" | "deny")).map(Value::from)
}

fn list_of(value: &Value) -> Option<Value> {
    value.as_array().map(|items| Value::Array(items.iter().filter(|item| item.is_string()).cloned().collect()))
}

fn bool_of(value: &Value) -> Option<Value> {
    value.as_bool().map(Value::Bool)
}

fn effort_of(value: &Value) -> Option<Value> {
    value.as_str().filter(|effort| matches!(*effort, "low" | "medium" | "high")).map(Value::from)
}

/// `agents.compact`: "off" or a percent of the context ("90"); the config
/// keeps `compaction.enabled` and `thresholdPercent` as a share (0.9).
fn compact_enabled(value: &Value) -> Option<Value> {
    Some(Value::Bool(value.as_str() != Some("off")))
}

fn compact_off(value: &Value) -> Option<Value> {
    (value.as_bool() == Some(false)).then(|| Value::from("off"))
}

fn compact_share(value: &Value) -> Option<Value> {
    value.as_str().and_then(|percent| percent.parse::<f64>().ok()).map(|percent| json!(percent / 100.))
}

fn compact_from_share(value: &Value) -> Option<Value> {
    let percent = (value.as_f64()? * 100.).round() as i64;
    matches!(percent, 80 | 90 | 95).then(|| Value::from(percent.to_string()))
}

/// A model selector for a role, `""` for none (the key goes).
fn selector(value: &Value) -> Option<Value> {
    value.as_str().filter(|selector| !selector.is_empty()).map(Value::from)
}

fn routing_of(value: &Value) -> Option<Value> {
    value.as_str().filter(|routing| matches!(*routing, "inherit" | "mixed")).map(Value::from)
}

fn lead_effort_of(value: &Value) -> Option<Value> {
    value.as_str().filter(|effort| matches!(*effort, "off" | "low" | "medium" | "high")).map(Value::from)
}

const SYNCED: &[Synced] = &[
    Synced { id: ids::ALLOW_EDIT, path: &["approvals", "edit"], to_config: same, from_config: policy_of },
    Synced { id: ids::ALLOW_RUN, path: &["approvals", "run"], to_config: same, from_config: policy_of },
    Synced { id: ids::ALLOW_DELETE, path: &["approvals", "delete"], to_config: same, from_config: policy_of },
    Synced { id: ids::ALLOW_INTERNET, path: &["approvals", "internet"], to_config: same, from_config: policy_of },
    Synced { id: ids::ALLOW_PUSH, path: &["approvals", "publish"], to_config: same, from_config: policy_of },
    Synced { id: ids::ALLOWED_COMMANDS, path: &["approvals", "allowedCommands"], to_config: same, from_config: list_of },
    Synced { id: ids::TOOLS_READ, path: &["approvals", "mcp", "read"], to_config: same, from_config: policy_of },
    Synced { id: ids::TOOLS_CHANGE, path: &["approvals", "mcp", "change"], to_config: same, from_config: policy_of },
    Synced { id: ids::NEVER_SEND, path: &["privacy", "neverSend"], to_config: same, from_config: list_of },
    Synced { id: ids::FILE_LIST, path: &["privacy", "fileList"], to_config: same, from_config: bool_of },
    Synced { id: ids::BROWSER, path: &["tools", "browser"], to_config: same, from_config: bool_of },
    Synced { id: ids::EFFORT, path: &["thinking"], to_config: same, from_config: effort_of },
    Synced { id: ids::COMPACT, path: &["compaction", "enabled"], to_config: compact_enabled, from_config: compact_off },
    Synced { id: ids::COMPACT, path: &["compaction", "thresholdPercent"], to_config: compact_share, from_config: compact_from_share },
    Synced { id: ids::SUGGESTIONS_MODEL, path: &["roles", "suggestions"], to_config: selector, from_config: selector },
    Synced { id: ids::TITLES_MODEL, path: &["roles", "titles"], to_config: selector, from_config: selector },
    Synced { id: ids::ROUTING, path: &["routing"], to_config: same, from_config: routing_of },
    Synced { id: ids::LEAD_EFFORT, path: &["flockThinking"], to_config: same, from_config: lead_effort_of },
    Synced { id: ids::HEADS_UP, path: &["computer", "headsUp"], to_config: same, from_config: bool_of },
];

/// Once per launch: take over what an older dove kept only in the agent
/// runtime's config, then write the settings there.
pub fn init(cx: &mut App) {
    #[derive(Default)]
    struct Started;
    impl Global for Started {}
    if cx.has_global::<Started>() {
        return;
    }
    cx.set_global(Started);
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let mut config = read_config(&dir);
    carry_old_ask(&mut config);
    for synced in SYNCED {
        if store::own(synced.id, &Scope::User).is_some() {
            continue;
        }
        if let Some(value) = pointer(&config, synced.path).and_then(synced.from_config) {
            store::set(synced.id, &Scope::User, Some(value), cx);
        }
    }
    sync_agent_config(cx);
    refresh_spend(cx);
}

/// An older dove's "Ask" (`approvals.mode: "ask"`) asked before edits too.
/// Tasks now run on the mode `write`, under which an edit asks only when
/// `approvals.edit` says so: with no edit policy of its own, that "Ask"
/// becomes Edit files: Ask (`init` then takes it over and writes it back).
fn carry_old_ask(config: &mut Value) {
    let Some(approvals) = config.get_mut("approvals").and_then(Value::as_object_mut) else { return };
    if approvals.get("mode").and_then(Value::as_str) == Some("ask") && !approvals.contains_key("edit") {
        approvals.insert("edit".to_owned(), json!("ask"));
    }
}

/// Write the runtime's settings to its `config.json`, off the UI thread.
/// Each synced setting's `on_change`. A setting the user never set in dove
/// leaves the config alone while it holds nothing, or a value the page has
/// no choice for (`"thinking": "xhigh"`): only a reset writes the default
/// over a value the page could show. Unchanged values aren't written. Once
/// a model's role or the routing is written, the roles are read again, so
/// what names them (the suggestion hint's model) follows.
pub fn sync_agent_config(cx: &mut App) {
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let values: Vec<(&'static Synced, bool, Option<Value>)> = SYNCED
        .iter()
        .map(|synced| (synced, store::own(synced.id, &Scope::User).is_some(), (synced.to_config)(&store::value(synced.id, None))))
        .collect();
    let write = cx.background_executor().spawn(async move {
        let config = read_config(&dir);
        let mut roles_changed = false;
        for (synced, own, value) in values {
            let held = pointer(&config, synced.path);
            if held == value.as_ref() || (!own && held.and_then(synced.from_config).is_none()) {
                continue;
            }
            match dove_agent::save_config_value(&dir, synced.path, value) {
                Ok(()) => roles_changed |= matches!(synced.path, ["roles", ..] | ["routing"]),
                Err(error) => log::warn!("writing {} to the agent config: {error:#}", synced.path.join(".")),
            }
        }
        roles_changed
    });
    cx.spawn(async move |cx| {
        if write.await {
            cx.update(models::reload_roles);
        }
    })
    .detach();
    tasks::reload_default_permission(cx);
}

fn read_config(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("config.json")).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null)
}

fn pointer<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |at, key| at.get(*key))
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
    let mut starred: Vec<String> = store::get(ids::STARRED, None);
    match starred.iter().position(|known| known == model) {
        Some(at) => {
            starred.remove(at);
        }
        None => starred.push(model.to_owned()),
    }
    store::set(ids::STARRED, &Scope::User, Some(json!(starred)), cx);
}

/// Start new tasks in Ask or Always allow (`approvals.mode`).
pub fn set_new_task_permission(permission: tasks::Permission, cx: &mut App) {
    let mode = match permission {
        tasks::Permission::Ask => dove_agent::ApprovalMode::Write,
        tasks::Permission::AlwaysAllow => dove_agent::ApprovalMode::Yolo,
    };
    let Some(dir) = dove_agents::native::agent_dir() else { return };
    let saved = cx.background_executor().spawn(async move { dove_agent::save_approval_mode(&dir, mode) });
    cx.spawn(async move |cx| {
        if let Err(error) = saved.await {
            log::warn!("saving how new tasks start: {error:#}");
        }
        cx.update(tasks::reload_default_permission);
    })
    .detach();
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
    fn compaction_reads_back_only_the_percents_the_page_offers() {
        assert_eq!(compact_share(&json!("90")), Some(json!(0.9)));
        assert_eq!(compact_enabled(&json!("off")), Some(json!(false)));
        assert_eq!(compact_share(&json!("off")), None, "off drops the threshold");
        assert_eq!(compact_from_share(&json!(0.8)), Some(json!("80")));
        assert_eq!(compact_from_share(&json!(0.83)), None, "a hand-set share stays the config's");
        assert_eq!(compact_off(&json!(false)), Some(json!("off")));
        assert_eq!(policy_of(&json!("sometimes")), None);
        assert_eq!(pointer(&json!({"approvals": {"mcp": {"read": "ask"}}}), &["approvals", "mcp", "read"]), Some(&json!("ask")));
    }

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
        // What dove 0.1.2 saved for "Ask before edits and commands".
        let mut config = json!({"approvals": {"mode": "ask"}, "thinking": "medium"});
        carry_old_ask(&mut config);
        assert_eq!(pointer(&config, &["approvals", "edit"]).and_then(policy_of), Some(json!("ask")));
        // Tasks run on `write`: the edit still waits for the user.
        let mut policy = ApprovalPolicy::new(ApprovalMode::AlwaysAsk);
        policy.rules = Rules::from_json(config.get("approvals"));
        policy.set_session_mode(Some(ApprovalMode::Write));
        let edit = ToolTier { tier: Tier::Write, override_reason: None };
        assert_eq!(policy.decide("edit", &edit), Decision::Prompt { reason: None });
        // An edit policy of its own, or another mode, is left as it is.
        for kept in [json!({"approvals": {"mode": "ask", "edit": "allow"}}), json!({"approvals": {"mode": "write"}}), json!({})] {
            let mut config = kept.clone();
            carry_old_ask(&mut config);
            assert_eq!(config, kept);
        }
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
