//! Injected `DOVE_*` editor and workspace context environment variables,
//! `${DOVE_*}` template interpolation, task resolution, and cross-platform
//! shell invocation formatting.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::model::{HidePolicy, RevealPolicy, ShellSpec, TaskDefinition, TaskSource};

/// Maximum UTF-8 byte length placed into `DOVE_SELECTED_TEXT` so huge editor
/// selections never overflow OS environment block limits on Windows/macOS/Linux.
pub const MAX_SELECTED_TEXT_BYTES: usize = 16 * 1024;

pub const ENV_FILE: &str = "DOVE_FILE";
pub const ENV_RELATIVE_FILE: &str = "DOVE_RELATIVE_FILE";
pub const ENV_ROW: &str = "DOVE_ROW";
pub const ENV_COLUMN: &str = "DOVE_COLUMN";
pub const ENV_SYMBOL: &str = "DOVE_SYMBOL";
pub const ENV_SELECTED_TEXT: &str = "DOVE_SELECTED_TEXT";
pub const ENV_WORKTREE_ROOT: &str = "DOVE_WORKTREE_ROOT";

/// Live editor and workspace context captured right before spawning a task.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskContext {
    /// Absolute path of the active file -> `DOVE_FILE`.
    pub file: Option<PathBuf>,
    /// Active file path relative to the worktree root -> `DOVE_RELATIVE_FILE`.
    pub relative_file: Option<String>,
    /// 1-based cursor line number -> `DOVE_ROW`.
    pub row: Option<usize>,
    /// 1-based cursor column number -> `DOVE_COLUMN`.
    pub column: Option<usize>,
    /// Symbol under cursor from Tree-sitter/LSP outline -> `DOVE_SYMBOL`.
    pub symbol: Option<String>,
    /// Currently selected text (UTF-8-safely capped at [`MAX_SELECTED_TEXT_BYTES`]) -> `DOVE_SELECTED_TEXT`.
    pub selected_text: Option<String>,
    /// Active project/worktree root directory -> `DOVE_WORKTREE_ROOT`.
    pub worktree_root: Option<PathBuf>,
}

impl TaskContext {
    /// Convert all populated context fields into `DOVE_*` environment variables.
    pub fn to_env_vars(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Some(file) = &self.file {
            env.insert(ENV_FILE.to_owned(), file.to_string_lossy().into_owned());
        }
        if let Some(rel) = &self.relative_file {
            env.insert(ENV_RELATIVE_FILE.to_owned(), rel.clone());
        }
        if let Some(row) = self.row {
            env.insert(ENV_ROW.to_owned(), row.to_string());
        }
        if let Some(col) = self.column {
            env.insert(ENV_COLUMN.to_owned(), col.to_string());
        }
        if let Some(symbol) = &self.symbol
            && !symbol.is_empty()
        {
            env.insert(ENV_SYMBOL.to_owned(), symbol.clone());
        }
        if let Some(sel) = &self.selected_text
            && !sel.is_empty()
        {
            env.insert(ENV_SELECTED_TEXT.to_owned(), truncate_utf8_bytes(sel, MAX_SELECTED_TEXT_BYTES).to_owned());
        }
        if let Some(root) = &self.worktree_root {
            env.insert(ENV_WORKTREE_ROOT.to_owned(), root.to_string_lossy().into_owned());
        }
        env
    }
}

/// Truncate `text` to at most `max_bytes` bytes without ever splitting a UTF-8
/// scalar value.
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Expand `${VAR}`, `${VAR:default}`, and `${VAR:-default}` placeholders inside
/// `template` using `env`.
///
/// - Any variable present in `env` with a non-empty value expands to that value.
/// - Any `DOVE_*` variable absent or empty expands to its `:default` / `:-default`
///   fallback when provided, or the empty string `""` otherwise.
/// - Non-`DOVE_*` placeholders that are absent from `env` and carry no default
///   are preserved verbatim so shell environment variables (e.g. `${HOME}`)
///   remain intact for the shell.
pub fn interpolate_vars(template: &str, env: &BTreeMap<String, String>) -> String {
    if !template.contains("${") {
        return template.to_owned();
    }
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'{'
            && let Some(rel_end) = template[i + 2..].find('}')
        {
            let inner = &template[i + 2..i + 2 + rel_end];
            if let Some(expanded) = expand_placeholder(inner, env) {
                out.push_str(&expanded);
                i += 2 + rel_end + 1;
                continue;
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn expand_placeholder(inner: &str, env: &BTreeMap<String, String>) -> Option<String> {
    if inner.is_empty() {
        return None;
    }
    let (name, default) = match inner.split_once(':') {
        Some((n, rest)) => {
            let fallback = rest.strip_prefix('-').unwrap_or(rest);
            (n, Some(fallback))
        }
        None => (inner, None),
    };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }

    if let Some(val) = env.get(name) {
        if !val.is_empty() {
            return Some(val.clone());
        }
        if let Some(fallback) = default {
            return Some(fallback.to_owned());
        }
        return Some(String::new());
    }

    if let Some(fallback) = default {
        return Some(fallback.to_owned());
    }

    if name.starts_with("DOVE_") { Some(String::new()) } else { None }
}

/// A task definition fully interpolated against a concrete [`TaskContext`],
/// ready to spawn in a terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedTask {
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub reveal: RevealPolicy,
    pub hide: HidePolicy,
    pub use_new_terminal: bool,
    pub allow_concurrent_runs: bool,
    pub shell: ShellSpec,
    pub source: TaskSource,
}

/// Resolve `task` against `context`:
/// 1. Generate all `DOVE_*` context env vars.
/// 2. Interpolate task-level `env` values against the context vars and merge them on top.
/// 3. Interpolate `command`, `args`, and `cwd` against the merged env map.
/// 4. Resolve relative `cwd` against `context.worktree_root` (defaulting to `worktree_root` when omitted).
pub fn resolve_task(task: &TaskDefinition, context: &TaskContext) -> ResolvedTask {
    let context_env = context.to_env_vars();
    let mut env = context_env.clone();
    for (k, v) in &task.env {
        env.insert(k.clone(), interpolate_vars(v, &context_env));
    }

    let command = interpolate_vars(&task.command, &env);
    let args = task.args.iter().map(|a| interpolate_vars(a, &env)).collect();
    let cwd = match &task.cwd {
        Some(raw) => {
            let expanded = interpolate_vars(raw, &env);
            let trimmed = expanded.trim();
            if trimmed.is_empty() {
                context.worktree_root.clone()
            } else {
                let p = PathBuf::from(trimmed);
                if p.is_relative() {
                    match &context.worktree_root {
                        Some(root) => Some(root.join(p)),
                        None => Some(p),
                    }
                } else {
                    Some(p)
                }
            }
        }
        None => context.worktree_root.clone(),
    };

    ResolvedTask {
        label: task.label.clone(),
        command,
        args,
        cwd,
        env,
        reveal: task.reveal,
        hide: task.hide,
        use_new_terminal: task.use_new_terminal,
        allow_concurrent_runs: task.allow_concurrent_runs,
        shell: task.shell.clone(),
        source: task.source.clone(),
    }
}

/// Build the concrete `(program, args)` command line to spawn inside a PTY
/// given a [`ResolvedTask`] and the host's default shell `(program, args)`.
pub fn build_shell_invocation(resolved: &ResolvedTask, default_shell: (&str, &[String])) -> (String, Vec<String>) {
    let (program, mut shell_args, explicit_args) = match &resolved.shell {
        ShellSpec::System => (default_shell.0.to_owned(), default_shell.1.to_vec(), false),
        ShellSpec::Program(prog) => (prog.clone(), Vec::new(), false),
        ShellSpec::WithArgs { program, args } => (program.clone(), args.clone(), true),
    };

    let stem = Path::new(&program).file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();

    let is_powershell = matches!(stem.as_str(), "pwsh" | "powershell");
    let is_cmd = stem == "cmd";
    let is_fish = stem == "fish";

    let already_has_command_flag = explicit_args
        && shell_args.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            matches!(lower.as_str(), "-c" | "-lc" | "/c" | "-command" | "-encodedcommand")
        });

    if is_powershell {
        let script = if resolved.args.is_empty() {
            resolved.command.clone()
        } else {
            let mut parts = Vec::with_capacity(resolved.args.len() + 1);
            parts.push(format!("& {}", quote_powershell(&resolved.command)));
            for arg in &resolved.args {
                parts.push(quote_powershell(arg));
            }
            parts.join(" ")
        };
        if !already_has_command_flag {
            shell_args.push("-Command".into());
        }
        shell_args.push(script);
        return (program, shell_args);
    }

    if is_cmd {
        let script = if resolved.args.is_empty() {
            resolved.command.clone()
        } else {
            let mut parts = Vec::with_capacity(resolved.args.len() + 1);
            parts.push(quote_cmd(&resolved.command));
            for arg in &resolved.args {
                parts.push(quote_cmd(arg));
            }
            parts.join(" ")
        };
        if !already_has_command_flag {
            shell_args.push("/D".into());
            shell_args.push("/S".into());
            shell_args.push("/C".into());
        }
        // With `/S /C`, `cmd.exe` always strips exactly one outer pair of quotes,
        // keeping quoted commands and arguments intact (e.g. `"C:\Program Files\..." "arg"`).
        shell_args.push(format!("\"{script}\""));
        return (program, shell_args);
    }

    // POSIX shells (bash, zsh, sh, dash, fish, etc.)
    if resolved.args.is_empty() {
        if !already_has_command_flag {
            shell_args.push("-c".into());
        }
        shell_args.push(resolved.command.clone());
    } else if is_fish {
        let mut parts = Vec::with_capacity(resolved.args.len() + 1);
        parts.push(quote_fish(&resolved.command));
        for arg in &resolved.args {
            parts.push(quote_fish(arg));
        }
        if !already_has_command_flag {
            shell_args.push("-c".into());
        }
        shell_args.push(parts.join(" "));
    } else if already_has_command_flag {
        let mut parts = Vec::with_capacity(resolved.args.len() + 1);
        parts.push(quote_posix(&resolved.command));
        for arg in &resolved.args {
            parts.push(quote_posix(arg));
        }
        shell_args.push(parts.join(" "));
    } else {
        // Exact argv preservation via positional parameters for POSIX sh/bash/zsh:
        // works for both external programs and shell builtins with zero quoting hazards.
        shell_args.push("-c".into());
        shell_args.push("\"$@\"".into());
        shell_args.push("_".into());
        shell_args.push(resolved.command.clone());
        shell_args.extend(resolved.args.iter().cloned());
    }

    (program, shell_args)
}

fn quote_posix(arg: &str) -> String {
    if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b'+')) {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn quote_fish(arg: &str) -> String {
    if !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b':' | b'=' | b'+')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

fn quote_powershell(arg: &str) -> String {
    // PowerShell treats ASCII `'` and Unicode curly single quotes (`‘`, `’`, `‚`, `‛`)
    // as single-quote string delimiters; doubling each prevents string breakout.
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

fn quote_cmd(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'\\' | b':' | b'=' | b'+'))
    {
        return arg.to_owned();
    }
    // Wrap in `"..."` with balanced quote parity so `cmd.exe` keeps `&`, `|`, `<`, `>`,
    // `(`, `)`, and `^` strictly inside quotes, sanitize `\r`/`\n` (which always terminate
    // a cmd command line), break out of quotes for `^%` / `^!` so env/delayed expansion
    // cannot occur, and double trailing backslashes before the closing quote.
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut trailing_backslashes = 0usize;
    let mut chars = arg.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                trailing_backslashes = 0;
                out.push(' ');
            }
            '\n' => {
                trailing_backslashes = 0;
                out.push(' ');
            }
            '"' => {
                trailing_backslashes = 0;
                out.push_str("\"\"");
            }
            '%' => {
                trailing_backslashes = 0;
                out.push_str("\"^%\"");
            }
            '!' => {
                trailing_backslashes = 0;
                out.push_str("\"^!\"");
            }
            '\\' => {
                trailing_backslashes += 1;
                out.push('\\');
            }
            _ => {
                trailing_backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..trailing_backslashes {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{TaskDefinition, TaskSource};

    fn sample_context() -> TaskContext {
        TaskContext {
            file: Some(PathBuf::from("/workspace/src/main.rs")),
            relative_file: Some("src/main.rs".into()),
            row: Some(42),
            column: Some(9),
            symbol: Some("run_tests".into()),
            selected_text: Some("let x = 1;".into()),
            worktree_root: Some(PathBuf::from("/workspace")),
        }
    }

    #[test]
    fn generates_all_dove_env_vars_and_truncates_huge_multibyte_selection_safely() {
        let mut ctx = sample_context();
        // 100 KB of 4-byte emoji characters (🦀 = 4 bytes each).
        let huge = "🦀".repeat(25_000);
        assert_eq!(huge.len(), 100_000);
        ctx.selected_text = Some(huge);

        let env = ctx.to_env_vars();
        assert_eq!(env.get(ENV_FILE).map(String::as_str), Some("/workspace/src/main.rs"));
        assert_eq!(env.get(ENV_RELATIVE_FILE).map(String::as_str), Some("src/main.rs"));
        assert_eq!(env.get(ENV_ROW).map(String::as_str), Some("42"));
        assert_eq!(env.get(ENV_COLUMN).map(String::as_str), Some("9"));
        assert_eq!(env.get(ENV_SYMBOL).map(String::as_str), Some("run_tests"));
        assert_eq!(env.get(ENV_WORKTREE_ROOT).map(String::as_str), Some("/workspace"));

        let bounded = env.get(ENV_SELECTED_TEXT).unwrap();
        assert!(bounded.len() <= MAX_SELECTED_TEXT_BYTES);
        assert!(bounded.len() > MAX_SELECTED_TEXT_BYTES - 4);
        assert!(bounded.chars().all(|c| c == '🦀'));

        // Edge case: 3-byte UTF-8 chars right across boundary.
        let cjk = "漢".repeat(6_000); // 18_000 bytes
        let cut = truncate_utf8_bytes(&cjk, MAX_SELECTED_TEXT_BYTES);
        assert!(cut.len() <= MAX_SELECTED_TEXT_BYTES);
        assert_eq!(cut.len() % 3, 0);
    }

    #[test]
    fn interpolates_vars_defaults_and_preserves_unknown_shell_vars() {
        let ctx = TaskContext {
            file: Some(PathBuf::from("/repo/lib.rs")),
            relative_file: Some("lib.rs".into()),
            row: Some(12),
            column: Some(3),
            symbol: None,
            selected_text: None,
            worktree_root: Some(PathBuf::from("/repo")),
        };
        let env = ctx.to_env_vars();

        assert_eq!(interpolate_vars("${DOVE_RELATIVE_FILE}:${DOVE_ROW}:${DOVE_COLUMN}", &env), "lib.rs:12:3");
        assert_eq!(interpolate_vars("cargo test ${DOVE_SYMBOL:all_tests}", &env), "cargo test all_tests");
        assert_eq!(interpolate_vars("cargo test ${DOVE_SYMBOL:-fallback_test}", &env), "cargo test fallback_test");
        assert_eq!(interpolate_vars("sym=${DOVE_SYMBOL}", &env), "sym=");
        assert_eq!(interpolate_vars("home=${HOME} file=${DOVE_FILE}", &env), "home=${HOME} file=/repo/lib.rs");
        assert_eq!(interpolate_vars("unclosed ${DOVE_FILE", &env), "unclosed ${DOVE_FILE");
    }

    #[test]
    fn resolves_command_args_cwd_and_env_with_relative_cwd() {
        let task = TaskDefinition {
            label: "test symbol".into(),
            command: "${RUNNER}".into(),
            args: vec!["test".into(), "${DOVE_SYMBOL}".into(), "--file=${DOVE_RELATIVE_FILE}:${DOVE_ROW}".into()],
            cwd: Some("crates/app".into()),
            env: BTreeMap::from([("RUNNER".into(), "cargo".into()), ("TARGET_FILE".into(), "${DOVE_FILE}".into())]),
            reveal: RevealPolicy::OnError,
            hide: HidePolicy::OnSuccess,
            use_new_terminal: false,
            allow_concurrent_runs: false,
            shell: ShellSpec::System,
            tags: vec!["rust".into()],
            source: TaskSource::User(PathBuf::from("tasks.jsonc")),
        };
        let ctx = sample_context();
        let resolved = resolve_task(&task, &ctx);

        assert_eq!(resolved.command, "cargo");
        assert_eq!(resolved.args, vec!["test", "run_tests", "--file=src/main.rs:42"]);
        assert_eq!(resolved.cwd, Some(PathBuf::from("/workspace").join("crates/app")));
        assert_eq!(resolved.env.get("TARGET_FILE").map(String::as_str), Some("/workspace/src/main.rs"));
        assert_eq!(resolved.env.get(ENV_SYMBOL).map(String::as_str), Some("run_tests"));
    }

    #[test]
    fn builds_shell_invocations_for_posix_powershell_and_cmd() {
        let base = TaskDefinition {
            label: "run".into(),
            command: "cargo".into(),
            args: vec!["test".into(), "my test".into()],
            cwd: None,
            env: BTreeMap::new(),
            reveal: RevealPolicy::Always,
            hide: HidePolicy::Never,
            use_new_terminal: false,
            allow_concurrent_runs: false,
            shell: ShellSpec::System,
            tags: Vec::new(),
            source: TaskSource::User(PathBuf::from("tasks.jsonc")),
        };
        let resolved = resolve_task(&base, &TaskContext::default());

        let (prog, args) = build_shell_invocation(&resolved, ("/bin/bash", &[]));
        assert_eq!(prog, "/bin/bash");
        assert_eq!(args, vec!["-c", "\"$@\"", "_", "cargo", "test", "my test"]);

        let (prog, args) = build_shell_invocation(&resolved, ("pwsh.exe", &["-NoLogo".into()]));
        assert_eq!(prog, "pwsh.exe");
        assert_eq!(args, vec!["-NoLogo", "-Command", "& 'cargo' 'test' 'my test'"]);

        let (prog, args) = build_shell_invocation(&resolved, ("cmd.exe", &[]));
        assert_eq!(prog, "cmd.exe");
        assert_eq!(args, vec!["/D", "/S", "/C", "\"cargo test \"my test\"\""]);

        // Fish uses `quote_fish` (`\\` and `\'`), not POSIX `'\''`.
        let fish_task = TaskDefinition { command: "echo".into(), args: vec!["it's a \\path\\".into()], ..base.clone() };
        let fish_resolved = resolve_task(&fish_task, &TaskContext::default());
        let (prog, args) = build_shell_invocation(&fish_resolved, ("/usr/bin/fish", &[]));
        assert_eq!(prog, "/usr/bin/fish");
        assert_eq!(args, vec!["-c", "echo 'it\\'s a \\\\path\\\\'"]);

        // PowerShell doubles ASCII and Unicode curly single quotes (`‘`, `’`, `‚`, `‛`).
        let ps_task = TaskDefinition { command: "echo".into(), args: vec!["a'b‘c’d‚e‛f".into()], ..base.clone() };
        let ps_resolved = resolve_task(&ps_task, &TaskContext::default());
        let (_, ps_args) = build_shell_invocation(&ps_resolved, ("pwsh.exe", &[]));
        assert_eq!(ps_args, vec!["-Command", "& 'echo' 'a''b‘‘c’’d‚‚e‛‛f'"]);

        // cmd.exe quoting neutralizes newlines, `%`, `!`, quotes, and metacharacters under `/D /S /C "..."`.
        let cmd_task = TaskDefinition {
            command: r"C:\Program Files\tool.exe".into(),
            args: vec!["foo%OS%!VAR!".into(), "line1\r\n&calc".into(), "a\"&|<>()^b".into(), r"C:\trailing dir\".into()],
            ..base
        };
        let cmd_resolved = resolve_task(&cmd_task, &TaskContext::default());
        let (_, cmd_args) = build_shell_invocation(&cmd_resolved, ("cmd.exe", &[]));
        assert_eq!(cmd_args[..3], ["/D", "/S", "/C"]);
        let script = &cmd_args[3];
        assert!(script.starts_with('"') && script.ends_with('"'));
        assert!(!script.contains('\r') && !script.contains('\n'), "cmd script must not contain newlines: {script:?}");
        assert!(script.contains("\"C:\\Program Files\\tool.exe\""), "expected quoted program: {script:?}");
        assert!(script.contains("\"foo\"^%\"OS\"^%\"\"^!\"VAR\"^!\"\""), "expected escaped % and !: {script:?}");
        assert!(script.contains("\"line1 &calc\""), "expected newline-sanitized arg: {script:?}");
        assert!(script.contains("\"a\"\"&|<>()^b\""), "expected balanced quote escaping: {script:?}");
        assert!(script.contains("\"C:\\trailing dir\\\\\""), "expected doubled trailing backslash: {script:?}");
    }
}
