//! The environment that keeps commands from waiting on a human: no pagers,
//! no editors, no prompts, no progress animations, no colors.

use std::{path::Path, process::Command, sync::RwLock};

use super::{PreparedCommand, Shell};
use crate::tools::Scratch;

/// The user's own variables for every command (dove's Settings › Terminal ›
/// Extra environment), after [`NON_INTERACTIVE`] and before the call's own.
static USER_ENV: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

/// Give every command bash and `service` start from now on `env` too.
pub fn set_user_env(env: Vec<(String, String)>) {
    *USER_ENV.write().unwrap_or_else(std::sync::PoisonError::into_inner) = env;
}

/// Applied to every command bash and `service` run, before the call's own
/// environment (`ToolCx::env`).
const NON_INTERACTIVE: &[(&str, &str)] = &[
    // Pagers print straight through.
    ("PAGER", "cat"),
    ("GIT_PAGER", "cat"),
    ("MANPAGER", "cat"),
    ("GH_PAGER", "cat"),
    ("SYSTEMD_PAGER", ""),
    ("AWS_PAGER", ""),
    // Editors accept whatever is there.
    ("EDITOR", "true"),
    ("VISUAL", "true"),
    ("GIT_EDITOR", "true"),
    ("GIT_SEQUENCE_EDITOR", "true"),
    ("KUBE_EDITOR", "true"),
    // git fails instead of asking for credentials.
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    // Tools that check for automation behave accordingly.
    ("CI", "true"),
    ("DOVE_AGENT", "1"),
    ("TERM", "dumb"),
    ("NO_COLOR", "1"),
    ("CARGO_TERM_COLOR", "never"),
    ("CARGO_TERM_PROGRESS_WHEN", "never"),
    ("PYTHONUNBUFFERED", "1"),
    // Package managers: no prompts, progress bars or chatter.
    ("NPM_CONFIG_YES", "true"),
    ("NPM_CONFIG_FUND", "false"),
    ("NPM_CONFIG_AUDIT", "false"),
    ("NPM_CONFIG_PROGRESS", "false"),
    ("NPM_CONFIG_UPDATE_NOTIFIER", "false"),
    ("NO_UPDATE_NOTIFIER", "1"),
    ("YARN_ENABLE_PROGRESS_BARS", "false"),
    ("YARN_ENABLE_TELEMETRY", "0"),
    ("PIP_NO_INPUT", "1"),
    ("PIP_DISABLE_PIP_VERSION_CHECK", "1"),
    ("PIP_PROGRESS_BAR", "off"),
    ("COMPOSER_NO_INTERACTION", "1"),
    ("HOMEBREW_NO_AUTO_UPDATE", "1"),
    ("DEBIAN_FRONTEND", "noninteractive"),
    // Cloud and infrastructure CLIs.
    ("TF_INPUT", "0"),
    ("TF_IN_AUTOMATION", "1"),
    ("CLOUDSDK_CORE_DISABLE_PROMPTS", "1"),
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
];

/// The non-interactive environment for this platform, with what makes
/// programs write UTF-8 into the pipes ([`dove_os::spawn::UTF8_PIPES`]).
pub fn non_interactive_env() -> impl Iterator<Item = (&'static str, &'static str)> {
    NON_INTERACTIVE.iter().chain(dove_os::spawn::UTF8_PIPES).copied()
}

/// The model providers' keys: never in an agent's commands (Settings ›
/// Agents › Permission rules › Built in: "Your API keys").
pub const API_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "DEEPSEEK_API_KEY",
    "XAI_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "TOGETHER_API_KEY",
    "FIREWORKS_API_KEY",
    "CEREBRAS_API_KEY",
    "PERPLEXITY_API_KEY",
    "COHERE_API_KEY",
    "MOONSHOT_API_KEY",
    "DASHSCOPE_API_KEY",
    "HF_TOKEN",
];

/// Additional host/cloud/VCS/control environment variables stripped from
/// agent-spawned child processes unless explicitly re-added by the user in
/// Settings › Terminal › Extra environment.
const EXTRA_SCRUBBED_ENV: &[&str] =
    &["AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN", "GITHUB_TOKEN", "GH_TOKEN", "NPM_TOKEN", "CARGO_REGISTRY_TOKEN", "DOVE_AUTOMATION"];

/// Every credential/sensitive environment variable stripped from agent-spawned
/// processes: [`API_KEYS`], every provider credential var declared in the
/// bundled catalog (`dove_llm::catalog::spec`), and [`EXTRA_SCRUBBED_ENV`].
pub(crate) fn scrubbed_env_vars() -> Vec<&'static str> {
    let mut seen = std::collections::HashSet::new();
    let mut vars = Vec::new();
    for &key in API_KEYS {
        if seen.insert(key) {
            vars.push(key);
        }
    }
    for key in dove_llm::catalog::spec::providers().credential_env_vars() {
        if seen.insert(key) {
            vars.push(key);
        }
    }
    for &key in EXTRA_SCRUBBED_ENV {
        if seen.insert(key) {
            vars.push(key);
        }
    }
    vars
}

/// Remove every scrubbed credential variable from a `std::process::Command`.
pub(crate) fn scrub_std_command(command: &mut Command) {
    for key in scrubbed_env_vars() {
        command.env_remove(key);
    }
}

/// What the tool descriptions say about [`API_KEYS`], so the model can
/// explain a command failing for a missing key.
pub fn keys_removed() -> String {
    format!(
        "The model providers' API keys are removed from the environment of every command: {}. A command that needs one fails as if it were not set; tell the user they can add it in Settings › Terminal › Extra environment.",
        API_KEYS.iter().map(|key| format!("`{key}`")).collect::<Vec<_>>().join(", ")
    )
}

/// A command that runs `line` in `shell` with the non-interactive
/// environment, and with the session's scratch folder (made here) as its
/// temp folder: `TMPDIR`, `TMP`, `TEMP`, and `/tmp` in Git Bash. The caller
/// adds the call's own environment, which wins.
///
/// Git Bash gets the folder in its line only, never in the environment it
/// starts with: the first Git Bash process running takes `/tmp` for all of
/// the user's from its own `TMP`, and a session's folder is gone when the
/// session is, leaving every later one without a `/tmp`.
pub(crate) fn session_command(shell: &Shell, line: &str, scratch: Option<&Scratch>, script_dir: Option<&Path>) -> PreparedCommand {
    let scratch = scratch.filter(|scratch| scratch.ensure());
    let mut prepared = match scratch {
        Some(scratch) if shell.is_git_bash() => shell.prepared_command(&scratch.git_bash_line(line), script_dir),
        _ => shell.prepared_command(line, script_dir),
    };
    prepared.command.envs(non_interactive_env());
    scrub_std_command(&mut prepared.command);
    prepared.command.envs(USER_ENV.read().unwrap_or_else(std::sync::PoisonError::into_inner).iter().map(|(k, v)| (k, v)));
    if let Some(scratch) = scratch.filter(|_| !shell.is_git_bash()) {
        prepared.command.envs(scratch.env());
    }
    prepared
}
