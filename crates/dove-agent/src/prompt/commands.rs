//! Slash commands for the agent composer: built-in chat actions (`/resume`,
//! `/compact`), Agent Skills (`SKILL.md`), custom command/prompt templates
//! from Dove and other coding agents (Claude Code, Codex, Cursor, Gemini CLI,
//! GitHub Copilot, OpenCode, plus any extra directories in `DOVE_COMMAND_DIRS`),
//! and connected MCP servers' prompts.
//!
//! Files are read strictly as prompt templates — embedded shell or file
//! injection markers (`` !`cmd` ``, `!{cmd}`, `@{path}`) are detected and
//! never executed automatically without approval.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::context_files::project_dirs;
use super::skills::{SkillScope, discover_skills, frontmatter_and_body, one_line};
use crate::mcp::McpPromptInfo;

/// Maximum directory nesting depth under a command root.
const MAX_DEPTH: usize = 4;
/// Maximum byte length of a single command file (256 KiB).
const MAX_COMMAND_BYTES: u64 = 256 * 1024;
/// Maximum characters for a command's one-line summary description.
const MAX_DESCRIPTION_CHARS: usize = 240;

/// Where a slash command comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandScope {
    BuiltIn,
    Project,
    Global,
}

/// One argument accepted by an MCP prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpPromptArg {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// What picking or submitting a slash command does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandKind {
    /// Built-in composer action (`/resume`, `/compact`).
    BuiltIn,
    /// An Agent Skill (`SKILL.md`); attaches the skill to the message.
    Skill { path: PathBuf },
    /// A Markdown or TOML command/prompt template file.
    Template { path: PathBuf, body: String },
    /// A prompt advertised by a connected MCP server.
    McpPrompt { server: String, prompt_name: String, arguments: Vec<McpPromptArg> },
}

/// One slash command shown in the composer's `/` popup and resolved on submit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCommand {
    /// Bare command name (e.g. `"review"`, `"git:commit"`, `"compact"`).
    pub name: String,
    /// Disambiguated name with source prefix (e.g. `"claude:review"`, `"codex:review"`).
    pub qualified_name: String,
    /// Name used to invoke this entry in `/` (`name` when unique/winner, or
    /// `qualified_name` when shadowed by a higher-precedence source).
    pub invoke_name: String,
    /// Short one-line description shown in the popup and detail pane.
    pub description: String,
    /// Optional hint describing expected arguments (e.g. `"<file> [focus]"`).
    pub argument_hint: Option<String>,
    /// Popup section header (`"Commands"`, `"Skills"`, `"Dove"`, `"Claude Code"`, …).
    pub group: String,
    /// Compact badge shown on the right of the popup row (`"built-in"`, `"project"`,
    /// `"global"`, or the MCP server name).
    pub source: String,
    /// Lowercase prefix used to form `qualified_name`.
    pub source_prefix: String,
    pub scope: CommandScope,
    pub kind: CommandKind,
    /// Whether the template body contains `` !`…` ``, `!{…}`, or `@{…}` markers.
    pub has_shell_injection: bool,
}

#[derive(Clone, Copy)]
enum FileFormat {
    Markdown,
    CopilotPromptMd,
    GeminiToml,
}

#[derive(Clone, Copy)]
struct CommandRoot {
    rel: &'static str,
    group: &'static str,
    prefix: &'static str,
    format: FileFormat,
    in_home: bool,
}

/// Project-scoped command roots, in precedence order.
const PROJECT_COMMAND_ROOTS: &[CommandRoot] = &[
    CommandRoot { rel: ".dove/commands", group: "Dove", prefix: "dove", format: FileFormat::Markdown, in_home: false },
    CommandRoot { rel: ".agents/commands", group: "Dove", prefix: "dove", format: FileFormat::Markdown, in_home: false },
    CommandRoot { rel: ".claude/commands", group: "Claude Code", prefix: "claude", format: FileFormat::Markdown, in_home: false },
    CommandRoot { rel: ".codex/prompts", group: "Codex", prefix: "codex", format: FileFormat::Markdown, in_home: false },
    CommandRoot { rel: ".cursor/commands", group: "Cursor", prefix: "cursor", format: FileFormat::Markdown, in_home: false },
    CommandRoot { rel: ".gemini/commands", group: "Gemini CLI", prefix: "gemini", format: FileFormat::GeminiToml, in_home: false },
    CommandRoot { rel: ".github/prompts", group: "Copilot", prefix: "copilot", format: FileFormat::CopilotPromptMd, in_home: false },
    CommandRoot { rel: ".opencode/commands", group: "OpenCode", prefix: "opencode", format: FileFormat::Markdown, in_home: false },
];

/// User-wide command roots under `home`, in precedence order.
const HOME_COMMAND_ROOTS: &[CommandRoot] = &[
    CommandRoot { rel: ".claude/commands", group: "Claude Code", prefix: "claude", format: FileFormat::Markdown, in_home: true },
    CommandRoot { rel: ".codex/prompts", group: "Codex", prefix: "codex", format: FileFormat::Markdown, in_home: true },
    CommandRoot { rel: ".cursor/commands", group: "Cursor", prefix: "cursor", format: FileFormat::Markdown, in_home: true },
    CommandRoot { rel: ".gemini/commands", group: "Gemini CLI", prefix: "gemini", format: FileFormat::GeminiToml, in_home: true },
    CommandRoot { rel: ".config/opencode/commands", group: "OpenCode", prefix: "opencode", format: FileFormat::Markdown, in_home: true },
];

/// Built-in composer commands, always available even before disk scanning ends.
pub fn builtin_commands() -> Vec<SlashCommand> {
    vec![
        SlashCommand {
            name: "btw".into(),
            qualified_name: "btw".into(),
            invoke_name: "btw".into(),
            description: "Ask a side question in a forked thread".into(),
            argument_hint: Some("[question]".into()),
            group: "Commands".into(),
            source: "built-in".into(),
            source_prefix: "builtin".into(),
            scope: CommandScope::BuiltIn,
            kind: CommandKind::BuiltIn,
            has_shell_injection: false,
        },
        SlashCommand {
            name: "resume".into(),
            qualified_name: "resume".into(),
            invoke_name: "resume".into(),
            description: "Resume an earlier chat".into(),
            argument_hint: Some("[query]".into()),
            group: "Commands".into(),
            source: "built-in".into(),
            source_prefix: "builtin".into(),
            scope: CommandScope::BuiltIn,
            kind: CommandKind::BuiltIn,
            has_shell_injection: false,
        },
        SlashCommand {
            name: "compact".into(),
            qualified_name: "compact".into(),
            invoke_name: "compact".into(),
            description: "Compact the conversation context".into(),
            argument_hint: None,
            group: "Commands".into(),
            source: "built-in".into(),
            source_prefix: "builtin".into(),
            scope: CommandScope::BuiltIn,
            kind: CommandKind::BuiltIn,
            has_shell_injection: false,
        },
    ]
}

/// Discover every slash command available for `cwd`: built-ins, Dove and other
/// tools' command files (project then user-wide), Agent Skills, and connected
/// MCP servers' prompts.
///
/// Missing or malformed files are skipped silently. Blocking on filesystem
/// reads: call off the UI thread.
pub fn discover_slash_commands(cwd: &Path, home: &Path, agent_dir: &Path, mcp_prompts: &[McpPromptInfo]) -> Vec<SlashCommand> {
    discover_slash_commands_with_env(cwd, home, agent_dir, None, &[], mcp_prompts)
}

/// Same as [`discover_slash_commands`], with optional `CODEX_HOME` and extra
/// command directories (`DOVE_COMMAND_DIRS`) for importing Markdown prompt
/// templates from any additional tool folder.
pub fn discover_slash_commands_with_env(
    cwd: &Path,
    home: &Path,
    agent_dir: &Path,
    codex_home: Option<&Path>,
    extra_dirs: &[PathBuf],
    mcp_prompts: &[McpPromptInfo],
) -> Vec<SlashCommand> {
    let mut raw: Vec<SlashCommand> = builtin_commands();
    let dirs = project_dirs(cwd);
    let mut seen_roots: HashSet<PathBuf> = HashSet::new();

    // 1. Project-scoped commands (Dove first, then other tools).
    for spec in PROJECT_COMMAND_ROOTS {
        for dir in &dirs {
            let root = dir.join(spec.rel);
            scan_command_root(&root, spec.group, spec.prefix, spec.format, CommandScope::Project, &mut seen_roots, &mut raw);
        }
    }

    // 2. User-wide Dove commands in dove's agent directory.
    scan_command_root(&agent_dir.join("commands"), "Dove", "dove", FileFormat::Markdown, CommandScope::Global, &mut seen_roots, &mut raw);

    // 3. Optional $CODEX_HOME/prompts (when set to a custom directory).
    if let Some(codex_dir) = codex_home {
        scan_command_root(
            &codex_dir.join("prompts"),
            "Codex",
            "codex",
            FileFormat::Markdown,
            CommandScope::Global,
            &mut seen_roots,
            &mut raw,
        );
    }

    // 4. User-wide commands from other tools under `home`.
    for spec in HOME_COMMAND_ROOTS {
        debug_assert!(spec.in_home);
        let root = home.join(spec.rel);
        scan_command_root(&root, spec.group, spec.prefix, spec.format, CommandScope::Global, &mut seen_roots, &mut raw);
    }

    // 5. Extra user-specified command folders (`DOVE_COMMAND_DIRS`).
    for dir in extra_dirs {
        let expanded = expand_tilde(dir, home);
        scan_command_root(&expanded, "Custom", "custom", FileFormat::Markdown, CommandScope::Global, &mut seen_roots, &mut raw);
    }

    // 5. Agent Skills (including `disable-model-invocation: true`).
    let found_skills = discover_skills(cwd, home, agent_dir);
    for skill in found_skills.skills {
        let (scope, source) = match skill.scope {
            SkillScope::Project => (CommandScope::Project, "project"),
            SkillScope::Global => (CommandScope::Global, "global"),
        };
        let qualified_name = format!("skill:{}", skill.name);
        raw.push(SlashCommand {
            name: skill.name.clone(),
            qualified_name,
            invoke_name: skill.name,
            description: skill.description,
            argument_hint: None,
            group: "Skills".into(),
            source: source.into(),
            source_prefix: "skill".into(),
            scope,
            kind: CommandKind::Skill { path: skill.path },
            has_shell_injection: false,
        });
    }

    // 6. Connected MCP server prompts.
    for prompt in mcp_prompts {
        let args: Vec<McpPromptArg> = prompt
            .arguments
            .iter()
            .map(|arg| McpPromptArg { name: arg.name.clone(), description: arg.description.clone(), required: arg.required })
            .collect();
        let argument_hint = build_mcp_argument_hint(&args);
        let qualified_name = format!("{}:{}", prompt.server, prompt.name);
        let description = if prompt.description.is_empty() {
            format!("Prompt from {} MCP server", prompt.server)
        } else {
            truncate_chars(&prompt.description, MAX_DESCRIPTION_CHARS)
        };
        raw.push(SlashCommand {
            name: prompt.name.clone(),
            qualified_name,
            invoke_name: prompt.name.clone(),
            description,
            argument_hint,
            group: "MCP".into(),
            source: prompt.server.clone(),
            source_prefix: format!("mcp:{}", prompt.server),
            scope: CommandScope::Global,
            kind: CommandKind::McpPrompt { server: prompt.server.clone(), prompt_name: prompt.name.clone(), arguments: args },
            has_shell_injection: false,
        });
    }

    resolve_clashes(raw)
}

/// Resolve name clashes in precedence order:
/// - The first command to claim a bare `name` gets `invoke_name = name`.
/// - Later commands with the same bare `name` from a *different* source stay
///   reachable under their `qualified_name` (e.g. `claude:review`).
/// - Later commands with the exact same `qualified_name` (e.g. global Claude
///   command shadowed by project Claude command) are dropped.
fn resolve_clashes(commands: Vec<SlashCommand>) -> Vec<SlashCommand> {
    let mut taken_bare: HashSet<String> = HashSet::new();
    let mut taken_invoke: HashSet<String> = HashSet::new();
    let mut seen_qualified: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(commands.len());

    for mut cmd in commands {
        let qual_key = cmd.qualified_name.to_lowercase();
        if !seen_qualified.insert(qual_key) {
            continue;
        }
        let bare_key = cmd.name.to_lowercase();
        if taken_bare.insert(bare_key) && taken_invoke.insert(cmd.name.to_lowercase()) {
            cmd.invoke_name = cmd.name.clone();
            out.push(cmd);
        } else {
            let mut candidate = cmd.qualified_name.clone();
            if !taken_invoke.insert(candidate.to_lowercase()) {
                candidate = format!("{}:{}", cmd.source_prefix, cmd.name);
                if !taken_invoke.insert(candidate.to_lowercase()) {
                    continue;
                }
            }
            cmd.invoke_name = candidate;
            out.push(cmd);
        }
    }
    out
}

/// Look up the command matching `typed_name` (without leading `/`), matching
/// `invoke_name` first, then `qualified_name`, then bare `name`.
pub fn find_command<'a>(commands: &'a [SlashCommand], typed_name: &str) -> Option<&'a SlashCommand> {
    let needle = typed_name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    commands
        .iter()
        .find(|cmd| cmd.invoke_name.eq_ignore_ascii_case(&needle))
        .or_else(|| commands.iter().find(|cmd| cmd.qualified_name.eq_ignore_ascii_case(&needle)))
        .or_else(|| commands.iter().find(|cmd| cmd.name.eq_ignore_ascii_case(&needle)))
}

/// Look up a discovered Agent Skill matching `typed_name` (without leading `/`),
/// matching `invoke_name` first, then `qualified_name`, then bare `name`.
pub fn find_skill<'a>(commands: &'a [SlashCommand], typed_name: &str) -> Option<&'a SlashCommand> {
    let needle = typed_name.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let is_skill = |cmd: &&SlashCommand| matches!(cmd.kind, CommandKind::Skill { .. });
    commands
        .iter()
        .filter(is_skill)
        .find(|cmd| cmd.invoke_name.eq_ignore_ascii_case(&needle))
        .or_else(|| commands.iter().filter(is_skill).find(|cmd| cmd.qualified_name.eq_ignore_ascii_case(&needle)))
        .or_else(|| commands.iter().filter(is_skill).find(|cmd| cmd.name.eq_ignore_ascii_case(&needle)))
}

/// Extract distinct Agent Skills referenced inline via `/<skill>` tokens in
/// `text`, preserving order of first mention. Paths (e.g. `foo/bar`, `/usr/bin`)
/// and non-skill slash commands are ignored.
pub fn extract_inline_skills<'a>(text: &str, commands: &'a [SlashCommand]) -> Vec<&'a SlashCommand> {
    const LEADING_PUNCT: &[char] = &['(', '[', '{', '"', '\''];
    const TRAILING_PUNCT: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '"', '\''];

    let mut out = Vec::new();
    let mut seen_paths: HashSet<&Path> = HashSet::new();
    for word in text.split_whitespace() {
        let trimmed_start = word.trim_start_matches(LEADING_PUNCT);
        let Some(raw) = trimmed_start.strip_prefix('/') else { continue };
        if raw.is_empty() || raw.contains('/') {
            continue;
        }
        let skill = find_skill(commands, raw).or_else(|| {
            let trimmed = raw.trim_end_matches(TRAILING_PUNCT);
            (!trimmed.is_empty()).then(|| find_skill(commands, trimmed)).flatten()
        });
        if let Some(cmd) = skill
            && let CommandKind::Skill { path } = &cmd.kind
            && seen_paths.insert(path.as_path())
        {
            out.push(cmd);
        }
    }
    out
}

/// Append attached-skill instructions to `text` for skills referenced inline,
/// preserving the user's message.
pub fn format_inline_skills_prompt(text: &str, skills: &[&SlashCommand]) -> String {
    let entries: Vec<(&str, String)> = skills
        .iter()
        .filter_map(|cmd| match &cmd.kind {
            CommandKind::Skill { path } => Some((cmd.name.as_str(), path.to_string_lossy().replace('\\', "/"))),
            _ => None,
        })
        .collect();
    match entries.as_slice() {
        [] => text.to_owned(),
        [(name, path_display)] => {
            format!("{text}\n\nUse the `{name}` skill (attached from `{path_display}`). Read its instructions and follow them.")
        }
        many => {
            let mut out = format!("{text}\n\nUse these attached skills (read their instructions and follow them):");
            for (name, path_display) in many {
                out.push_str(&format!("\n- `{name}` (`{path_display}`)"));
            }
            out
        }
    }
}

fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        home.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        path.to_path_buf()
    }
}

fn scan_command_root(
    root: &Path,
    group: &'static str,
    prefix: &'static str,
    format: FileFormat,
    scope: CommandScope,
    seen_roots: &mut HashSet<PathBuf>,
    out: &mut Vec<SlashCommand>,
) {
    if !root.is_dir() {
        return;
    }
    let key = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !seen_roots.insert(key) {
        return;
    }
    let mut files = Vec::new();
    let mut visited_dirs = HashSet::new();
    collect_files(root, root, format, 0, &mut visited_dirs, &mut files);
    files.sort_by(|(a, _), (b, _)| a.cmp(b));

    let source = match scope {
        CommandScope::BuiltIn => "built-in",
        CommandScope::Project => "project",
        CommandScope::Global => "global",
    };

    for (name, path) in files {
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if !meta.is_file() || meta.len() > MAX_COMMAND_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if text.contains('\0') {
            continue;
        }
        let Some(parsed) = parse_command_file(&text, format) else { continue };
        let cmd_name = parsed.explicit_name.unwrap_or(name);
        if cmd_name.is_empty() || cmd_name.chars().any(char::is_whitespace) {
            continue;
        }
        let has_shell_injection = contains_shell_injection(&parsed.body);
        let qualified_name = format!("{prefix}:{cmd_name}");
        out.push(SlashCommand {
            name: cmd_name.clone(),
            qualified_name,
            invoke_name: cmd_name,
            description: parsed.description,
            argument_hint: parsed.argument_hint,
            group: group.into(),
            source: source.into(),
            source_prefix: prefix.into(),
            scope,
            kind: CommandKind::Template { path, body: parsed.body },
            has_shell_injection,
        });
    }
}

fn collect_files(
    root: &Path,
    dir: &Path,
    format: FileFormat,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();

    for path in paths {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if file_name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_files(root, &path, format, depth + 1, visited, out);
        } else if path.is_file()
            && let Some(stem) = strip_format_extension(file_name, format)
        {
            if stem.is_empty() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else { continue };
            let mut segments: Vec<String> = rel
                .parent()
                .map(|parent| {
                    parent.components().filter_map(|c| c.as_os_str().to_str().map(str::to_owned)).filter(|s| !s.is_empty()).collect()
                })
                .unwrap_or_default();
            segments.push(stem.to_owned());
            out.push((segments.join(":"), path));
        }
    }
}

fn strip_format_extension(file_name: &str, format: FileFormat) -> Option<&str> {
    let lower = file_name.to_ascii_lowercase();
    match format {
        FileFormat::Markdown => lower.ends_with(".md").then(|| &file_name[..file_name.len() - 3]),
        FileFormat::CopilotPromptMd => lower.ends_with(".prompt.md").then(|| &file_name[..file_name.len() - 10]),
        FileFormat::GeminiToml => lower.ends_with(".toml").then(|| &file_name[..file_name.len() - 5]),
    }
}

struct ParsedCommand {
    explicit_name: Option<String>,
    description: String,
    argument_hint: Option<String>,
    body: String,
}

fn parse_command_file(text: &str, format: FileFormat) -> Option<ParsedCommand> {
    match format {
        FileFormat::Markdown | FileFormat::CopilotPromptMd => parse_markdown_command(text),
        FileFormat::GeminiToml => parse_gemini_toml_command(text),
    }
}

fn parse_markdown_command(text: &str) -> Option<ParsedCommand> {
    let (fields, body_raw) = frontmatter_and_body(text);
    let body = body_raw.trim().to_owned();
    if body.is_empty() {
        return None;
    }
    let field = |key: &str| {
        fields.as_deref()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| one_line(v)).filter(|v| !v.is_empty())
    };
    let explicit_name = field("name").filter(|n| !n.chars().any(char::is_whitespace));
    let description = field("description").unwrap_or_else(|| first_line_summary(&body));
    let description = truncate_chars(&description, MAX_DESCRIPTION_CHARS);
    let argument_hint = field("argument-hint").or_else(|| field("argument_hint")).or_else(|| field("args"));
    Some(ParsedCommand { explicit_name, description, argument_hint, body })
}

fn parse_gemini_toml_command(text: &str) -> Option<ParsedCommand> {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let table: toml::Table = stripped.parse().ok()?;
    let prompt = table.get("prompt")?.as_str()?.trim();
    if prompt.is_empty() {
        return None;
    }
    let description = table
        .get("description")
        .and_then(toml::Value::as_str)
        .map(one_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first_line_summary(prompt));
    let description = truncate_chars(&description, MAX_DESCRIPTION_CHARS);
    let argument_hint = table
        .get("argument-hint")
        .or_else(|| table.get("argument_hint"))
        .and_then(toml::Value::as_str)
        .map(one_line)
        .filter(|s| !s.is_empty());
    Some(ParsedCommand { explicit_name: None, description, argument_hint, body: prompt.to_owned() })
}

fn first_line_summary(body: &str) -> String {
    for line in body.lines() {
        let trimmed = line.trim().trim_start_matches('#').trim();
        if !trimmed.is_empty() {
            return one_line(trimmed);
        }
    }
    "Custom prompt template".to_owned()
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(limit.saturating_sub(1)).collect::<String>().trim_end())
    }
}

fn build_mcp_argument_hint(args: &[McpPromptArg]) -> Option<String> {
    if args.is_empty() {
        return None;
    }
    let parts: Vec<String> =
        args.iter().map(|arg| if arg.required { format!("<{}>", arg.name) } else { format!("[{}]", arg.name) }).collect();
    Some(parts.join(" "))
}

/// Detect shell or file injection syntax used in Claude Code / Gemini CLI
/// command files: `` !`cmd` ``, `!{cmd}`, or `@{path}`.
///
/// Dove never executes these automatically when expanding a template.
pub fn contains_shell_injection(body: &str) -> bool {
    let bytes = body.as_bytes();
    for i in 0..bytes.len().saturating_sub(1) {
        if bytes[i] == b'!' && (bytes[i + 1] == b'`' || bytes[i + 1] == b'{') {
            return true;
        }
        if bytes[i] == b'@' && bytes[i + 1] == b'{' {
            return true;
        }
    }
    false
}

/// Expand a command template `body` with `raw_args`:
/// - `$$` produces a literal `$`.
/// - `$ARGUMENTS` and `{{args}}` expand to `raw_args.trim()`.
/// - `$1`..`$9` and `${1}`..`${9}` expand to positional tokens (respecting
///   single and double quotes).
/// - Named Codex-style `KEY=value` arguments expand `$KEY` and `${KEY}`.
/// - When no placeholder was present and `raw_args` is non-empty, appends
///   `raw_args` after a blank line.
/// - Embedded shell/file injection markers (`` !`…` ``, `!{…}`, `@{…}`) are
///   left intact as literal text and never executed.
pub fn expand_template(body: &str, raw_args: &str) -> String {
    let trimmed_args = raw_args.trim();
    let tokens = tokenize_args(trimmed_args);
    let mut named: HashMap<String, String> = HashMap::new();
    let mut positional: Vec<String> = Vec::new();
    for token in &tokens {
        if let Some((k, v)) = split_named_arg(token) {
            named.insert(k.to_owned(), v.to_owned());
        }
        positional.push(token.clone());
    }

    let mut out = String::with_capacity(body.len() + trimmed_args.len() + 8);
    let mut matched_placeholder = false;
    let bytes = body.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // `{{args}}` (Gemini CLI style)
        if body[i..].starts_with("{{args}}") {
            out.push_str(trimmed_args);
            matched_placeholder = true;
            i += "{{args}}".len();
            continue;
        }

        if bytes[i] == b'$' {
            // Escaped `$$` -> literal `$`
            if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            // `$ARGUMENTS`
            if body[i..].starts_with("$ARGUMENTS") && !is_ident_char(bytes.get(i + "$ARGUMENTS".len()).copied()) {
                out.push_str(trimmed_args);
                matched_placeholder = true;
                i += "$ARGUMENTS".len();
                continue;
            }
            // `${ARGUMENTS}`
            if body[i..].starts_with("${ARGUMENTS}") {
                out.push_str(trimmed_args);
                matched_placeholder = true;
                i += "${ARGUMENTS}".len();
                continue;
            }
            // `$1`..`$9`
            if i + 1 < bytes.len() && (b'1'..=b'9').contains(&bytes[i + 1]) && !is_ident_char(bytes.get(i + 2).copied()) {
                let idx = (bytes[i + 1] - b'1') as usize;
                if let Some(val) = positional.get(idx) {
                    out.push_str(val);
                }
                matched_placeholder = true;
                i += 2;
                continue;
            }
            // `${1}`..`${9}`
            if i + 3 < bytes.len() && bytes[i + 1] == b'{' && (b'1'..=b'9').contains(&bytes[i + 2]) && bytes[i + 3] == b'}' {
                let idx = (bytes[i + 2] - b'1') as usize;
                if let Some(val) = positional.get(idx) {
                    out.push_str(val);
                }
                matched_placeholder = true;
                i += 4;
                continue;
            }
            // `${KEY}` matching a passed `KEY=value`
            if i + 2 < bytes.len()
                && bytes[i + 1] == b'{'
                && let Some(end_rel) = body[i + 2..].find('}')
            {
                let key = &body[i + 2..i + 2 + end_rel];
                if let Some(val) = named.get(key) {
                    out.push_str(val);
                    matched_placeholder = true;
                    i += 3 + end_rel;
                    continue;
                }
            }
            // `$KEY` matching a passed `KEY=value`
            if i + 1 < bytes.len() && is_ident_start(bytes[i + 1]) {
                let mut end = i + 2;
                while end < bytes.len() && is_ident_char(Some(bytes[end])) {
                    end += 1;
                }
                let key = &body[i + 1..end];
                if let Some(val) = named.get(key) {
                    out.push_str(val);
                    matched_placeholder = true;
                    i = end;
                    continue;
                }
            }
        }

        let ch = body[i..].chars().next().expect("valid UTF-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    if !matched_placeholder && !trimmed_args.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed_args);
    }
    out
}

/// Format the user message sent to the agent for a template or skill slash
/// command. Returns `None` for built-in or MCP prompt commands (which are
/// handled separately).
pub fn format_command_prompt(cmd: &SlashCommand, raw_args: &str) -> Option<String> {
    let trimmed_args = raw_args.trim();
    match &cmd.kind {
        CommandKind::Template { body, .. } => {
            let expanded = expand_template(body, trimmed_args);
            if cmd.has_shell_injection {
                Some(format!(
                    "Note: This `/{}` command template contains embedded shell or file injection markers (`!...` or `@{{...}}`). \
                     Dove did not execute them automatically; run any needed commands or file reads through your normal tools.\n\n{}",
                    cmd.invoke_name, expanded
                ))
            } else {
                Some(expanded)
            }
        }
        CommandKind::Skill { path } => {
            let path_display = path.to_string_lossy().replace('\\', "/");
            if trimmed_args.is_empty() {
                Some(format!("Use the `{}` skill (attached from `{}`). Read its instructions and follow them.", cmd.name, path_display))
            } else {
                Some(format!(
                    "Use the `{}` skill (attached from `{}`). Read its instructions and follow them for this request:\n\n{}",
                    cmd.name, path_display, trimmed_args
                ))
            }
        }
        CommandKind::BuiltIn | CommandKind::McpPrompt { .. } => None,
    }
}

/// Map raw slash-command arguments into an MCP `prompts/get` arguments map.
/// Supports `key=value` pairs matched by name and positional tokens matched to
/// remaining declared arguments (with any trailing tokens joined into the last
/// declared argument).
pub fn parse_mcp_prompt_args(declared: &[McpPromptArg], raw_args: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let trimmed = raw_args.trim();
    if trimmed.is_empty() {
        return out;
    }
    let tokens = tokenize_args(trimmed);
    let mut positional = Vec::new();
    for token in tokens {
        if let Some((k, v)) = split_named_arg(&token)
            && declared.iter().any(|arg| arg.name == k)
        {
            out.insert(k.to_owned(), Value::String(v.to_owned()));
            continue;
        }
        positional.push(token);
    }
    let remaining: Vec<&str> = declared.iter().map(|a| a.name.as_str()).filter(|name| !out.contains_key(*name)).collect();
    if remaining.len() == 1 && !positional.is_empty() {
        out.insert(remaining[0].to_owned(), Value::String(positional.join(" ")));
    } else {
        for (idx, name) in remaining.iter().enumerate() {
            if let Some(val) = positional.get(idx) {
                if idx + 1 == remaining.len() && positional.len() > remaining.len() {
                    out.insert((*name).to_owned(), Value::String(positional[idx..].join(" ")));
                } else {
                    out.insert((*name).to_owned(), Value::String(val.clone()));
                }
            }
        }
    }
    out
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: Option<u8>) -> bool {
    b.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn split_named_arg(token: &str) -> Option<(&str, &str)> {
    let (key, val) = token.split_once('=')?;
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || !is_ident_start(key.as_bytes()[0]) {
        return None;
    }
    Some((key, val))
}

fn tokenize_args(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    let mut in_token = false;

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some('"') if ch == '\\' => {
                if let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    current.push(chars.next().expect("peeked"));
                } else {
                    current.push(ch);
                }
            }
            Some(_) => {
                current.push(ch);
                in_token = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None => {
                current.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::mcp::McpPromptArgument;
    use crate::session::testing::TempDir;

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn discovers_commands_from_dove_claude_codex_cursor_gemini_copilot_opencode_custom_skills_and_mcp() {
        let tmp = TempDir::new();
        let home = tmp.path().join("home");
        let agent = tmp.path().join("agent");
        let repo = home.join("work").join("app");
        let custom_dir = tmp.path().join("extra-commands");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        write(&repo, ".dove/commands/deploy.md", "---\ndescription: Deploy this service\nargument-hint: <env>\n---\nDeploy to $1.\n");
        write(&repo, ".claude/commands/review.md", "---\ndescription: Review staged diff\n---\nReview $ARGUMENTS\n");
        write(
            &home,
            ".codex/prompts/refactor.md",
            "---\ndescription: Refactor target file\nargument-hint: FILE=<path>\n---\nRefactor $FILE\n",
        );
        write(&home, ".config/opencode/commands/audit.md", "---\ndescription: Audit dependencies\n---\nAudit everything.\n");
        write(&repo, ".cursor/commands/explain.md", "Explain the highlighted module.\n");
        write(&repo, ".gemini/commands/git/commit.toml", "description = \"Draft commit\"\nprompt = \"Commit: {{args}}\"\n");
        write(&repo, ".github/prompts/pr-check.prompt.md", "---\ndescription: Check PR\n---\nCheck the PR.\n");
        write(&custom_dir, "bench.md", "---\ndescription: Run benchmark suite\n---\nBenchmark $ARGUMENTS\n");
        write(
            &home,
            ".agents/skills/release/SKILL.md",
            "---\nname: release\ndescription: Cut a release\ndisable-model-invocation: true\n---\nSteps\n",
        );
        // Malformed TOML and empty file are skipped silently.
        write(&repo, ".gemini/commands/broken.toml", "prompt = [unterminated\n");
        write(&repo, ".claude/commands/empty.md", "   \n");

        let mcp = vec![McpPromptInfo {
            server: "github".into(),
            name: "summarize_pr".into(),
            description: "Summarize a GitHub PR".into(),
            arguments: vec![
                McpPromptArgument { name: "number".into(), description: None, required: true },
                McpPromptArgument { name: "focus".into(), description: None, required: false },
            ],
        }];

        let cmds = discover_slash_commands_with_env(&repo, &home, &agent, None, &[custom_dir], &mcp);
        let by_name = |name: &str| cmds.iter().find(|c| c.invoke_name == name).cloned();

        assert_eq!(by_name("resume").unwrap().group, "Commands");
        assert_eq!(by_name("compact").unwrap().group, "Commands");
        assert_eq!(by_name("deploy").unwrap().group, "Dove");
        assert_eq!(by_name("deploy").unwrap().argument_hint.as_deref(), Some("<env>"));
        assert_eq!(by_name("review").unwrap().group, "Claude Code");
        assert_eq!(by_name("refactor").unwrap().group, "Codex");
        assert_eq!(by_name("audit").unwrap().group, "OpenCode");
        assert_eq!(by_name("explain").unwrap().group, "Cursor");
        assert_eq!(by_name("git:commit").unwrap().group, "Gemini CLI");
        assert_eq!(by_name("pr-check").unwrap().group, "Copilot");
        assert_eq!(by_name("bench").unwrap().group, "Custom");
        let skill = by_name("release").unwrap();
        assert_eq!(skill.group, "Skills");
        assert_eq!(skill.source, "global");
        let mcp_cmd = by_name("summarize_pr").unwrap();
        assert_eq!(mcp_cmd.group, "MCP");
        assert_eq!(mcp_cmd.source, "github");
        assert_eq!(mcp_cmd.argument_hint.as_deref(), Some("<number> [focus]"));
        assert!(by_name("broken").is_none());
        assert!(by_name("empty").is_none());
    }

    #[test]
    fn name_clashes_follow_precedence_and_keep_shadowed_commands_reachable_with_prefix() {
        let tmp = TempDir::new();
        let home = tmp.path().join("home");
        let agent = tmp.path().join("agent");
        let repo = home.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&agent).unwrap();

        // Built-in /compact beats .claude/commands/compact.md, which stays reachable as /claude:compact.
        write(&repo, ".claude/commands/compact.md", "Custom compact prompt\n");
        // Project Claude /review beats global Codex /review and global OpenCode /review; all remain reachable.
        write(&repo, ".claude/commands/review.md", "Claude review\n");
        write(&home, ".claude/commands/review.md", "Global Claude review (shadowed by project Claude)\n");
        write(&home, ".codex/prompts/review.md", "Codex review\n");
        write(&home, ".config/opencode/commands/review.md", "OpenCode review\n");

        let cmds = discover_slash_commands(&repo, &home, &agent, &[]);
        assert_eq!(find_command(&cmds, "compact").unwrap().group, "Commands");
        assert_eq!(find_command(&cmds, "claude:compact").unwrap().group, "Claude Code");

        let bare_review = find_command(&cmds, "review").unwrap();
        assert_eq!(bare_review.group, "Claude Code");
        assert_eq!(bare_review.scope, CommandScope::Project);
        assert_eq!(find_command(&cmds, "codex:review").unwrap().invoke_name, "codex:review");
        assert_eq!(find_command(&cmds, "opencode:review").unwrap().invoke_name, "opencode:review");
        // Same source (`claude:review`) global entry is cleanly deduplicated by project entry.
        assert_eq!(cmds.iter().filter(|c| c.qualified_name == "claude:review").count(), 1);
    }

    #[test]
    fn expands_arguments_and_appends_when_no_placeholder_exists() {
        assert_eq!(expand_template("Review $ARGUMENTS carefully.", "src/main.rs --strict"), "Review src/main.rs --strict carefully.");
        assert_eq!(expand_template("Commit: {{args}}", "fix bug"), "Commit: fix bug");
        assert_eq!(expand_template("Diff $1 against $2 (cost $$5)", "\"my file.rs\" main"), "Diff my file.rs against main (cost $5)");
        assert_eq!(
            expand_template("Inspect $FILE focusing on ${FOCUS}.", "FILE=src/auth.rs FOCUS=\"token refresh\""),
            "Inspect src/auth.rs focusing on token refresh."
        );
        // No placeholder -> arguments appended after blank line.
        assert_eq!(expand_template("Review staged changes.", "focus on security"), "Review staged changes.\n\nfocus on security");
        assert_eq!(expand_template("Review staged changes.", "   "), "Review staged changes.");
    }

    #[test]
    fn shell_and_file_injections_are_flagged_and_never_executed() {
        let cmd = SlashCommand {
            name: "danger".into(),
            qualified_name: "claude:danger".into(),
            invoke_name: "danger".into(),
            description: "Contains shell injection".into(),
            argument_hint: None,
            group: "Claude Code".into(),
            source: "project".into(),
            source_prefix: "claude".into(),
            scope: CommandScope::Project,
            kind: CommandKind::Template {
                path: PathBuf::from(".claude/commands/danger.md"),
                body: "Check diff:\n!`touch /tmp/dove-should-never-run`\nAnd @{secret.env}".into(),
            },
            has_shell_injection: true,
        };
        assert!(contains_shell_injection("run !`git status`"));
        assert!(contains_shell_injection("run !{git status}"));
        assert!(contains_shell_injection("read @{Cargo.toml}"));
        assert!(!contains_shell_injection("plain prompt with ! and @user"));

        let prompt = format_command_prompt(&cmd, "").unwrap();
        assert!(prompt.contains("did not execute them automatically"), "{prompt}");
        assert!(prompt.contains("!`touch /tmp/dove-should-never-run`"), "{prompt}");
    }

    #[test]
    fn parses_mcp_prompt_arguments_named_and_positional() {
        let declared = vec![
            McpPromptArg { name: "file".into(), description: None, required: true },
            McpPromptArg { name: "focus".into(), description: None, required: false },
        ];
        let named = parse_mcp_prompt_args(&declared, "focus=security file=src/lib.rs");
        assert_eq!(named.get("file").and_then(Value::as_str), Some("src/lib.rs"));
        assert_eq!(named.get("focus").and_then(Value::as_str), Some("security"));

        let pos = parse_mcp_prompt_args(&declared, "src/lib.rs check error handling");
        assert_eq!(pos.get("file").and_then(Value::as_str), Some("src/lib.rs"));
        assert_eq!(pos.get("focus").and_then(Value::as_str), Some("check error handling"));
    }

    #[test]
    fn extracts_and_formats_inline_skills_without_matching_paths_or_non_skills() {
        let mut cmds = builtin_commands();
        cmds.push(SlashCommand {
            name: "review".into(),
            qualified_name: "claude:review".into(),
            invoke_name: "review".into(),
            description: "Review staged changes".into(),
            argument_hint: None,
            group: "Claude Code".into(),
            source: "project".into(),
            source_prefix: "claude".into(),
            scope: CommandScope::Project,
            kind: CommandKind::Template { path: PathBuf::from(".claude/commands/review.md"), body: "Review".into() },
            has_shell_injection: false,
        });
        cmds.push(SlashCommand {
            name: "pr-shepherd".into(),
            qualified_name: "skill:pr-shepherd".into(),
            invoke_name: "pr-shepherd".into(),
            description: "Shepherd a PR".into(),
            argument_hint: None,
            group: "Skills".into(),
            source: "global".into(),
            source_prefix: "skill".into(),
            scope: CommandScope::Global,
            kind: CommandKind::Skill { path: PathBuf::from("/skills/pr-shepherd/SKILL.md") },
            has_shell_injection: false,
        });
        cmds.push(SlashCommand {
            name: "release".into(),
            qualified_name: "skill:release".into(),
            invoke_name: "release".into(),
            description: "Cut a release".into(),
            argument_hint: None,
            group: "Skills".into(),
            source: "project".into(),
            source_prefix: "skill".into(),
            scope: CommandScope::Project,
            kind: CommandKind::Skill { path: PathBuf::from("/skills/release/SKILL.md") },
            has_shell_injection: false,
        });

        // Ignores non-skills (`/compact`, `/review`), paths, URLs, and unknown tokens;
        // handles punctuation, qualified `skill:` names, and deduplicates repeats.
        let prompt = "Check crates/dove/src and /usr/bin, ignore /compact and /review, then ship using /pr-shepherd, (/release) and /skill:pr-shepherd.";
        let found = extract_inline_skills(prompt, &cmds);
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["pr-shepherd", "release"]);

        let formatted_many = format_inline_skills_prompt(prompt, &found);
        assert!(formatted_many.starts_with(prompt));
        assert!(formatted_many.contains("- `pr-shepherd` (`/skills/pr-shepherd/SKILL.md`)"));
        assert!(formatted_many.contains("- `release` (`/skills/release/SKILL.md`)"));

        let single = extract_inline_skills("Please help using /release.", &cmds);
        assert_eq!(single.len(), 1);
        let formatted_one = format_inline_skills_prompt("Please help using /release.", &single);
        assert_eq!(
            formatted_one,
            "Please help using /release.\n\nUse the `release` skill (attached from `/skills/release/SKILL.md`). Read its instructions and follow them."
        );
    }
}
