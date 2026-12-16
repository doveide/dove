//! Binary analysis for agents and its engine settings (Settings › Binary
//! analysis): Zword's compact tool set as the built-in MCP server `zword`
//! of every new task while "Agents can analyse binaries" is on, and the
//! engine's workers, memory and symbol path, applied at start and on every
//! change (servers started from then on use them).

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent::mcp::{BuiltinOpen, BuiltinServer, Builtins};
use dove_agents::ToolCall;
use dove_binary::{Engine, Tools};
use gpui_kit::{App, SharedString, Window};
use serde::{Deserialize, Serialize};

use super::ids;
use crate::settings::store;

/// When the top bar shows the Binary tab (Settings › Binary analysis ›
/// Show the Binary tab).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowTab {
    /// Once a binary is open in the project.
    WhenOpen,
    Always,
}

/// When the project at `root` shows the Binary tab.
pub fn show_binary_tab(root: &Path) -> ShowTab {
    match store::get::<String>(ids::BINARY_SHOW_TAB, Some(root)).as_str() {
        "always" => ShowTab::Always,
        _ => ShowTab::WhenOpen,
    }
}

/// Whether a binary opened in the project at `root` is analysed whole in the
/// background (every function decompiled) as soon as it opens.
pub fn analyze_on_open(root: &Path) -> bool {
    store::get(ids::BINARY_ANALYZE_ON_OPEN, Some(root))
}

/// Where what Dove learns of a binary (names, comments, types, patches) is
/// kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepIn {
    /// In the project's `.dove/binary`, to commit and share.
    Project,
    /// In Dove's own folder on this computer.
    ThisComputer,
}

/// Where the project at `root` keeps what Dove learns of its binaries.
pub fn where_to_keep(root: &Path) -> KeepIn {
    match store::get::<String>(ids::BINARY_KEEP_IN, Some(root)).as_str() {
        "computer" => KeepIn::ThisComputer,
        _ => KeepIn::Project,
    }
}

/// A way to start a program under the debugger (Settings › Binary analysis
/// › Debug targets): its name ("WSL · gdbserver") and the command that
/// starts a debug server speaking the GDB remote protocol on its standard
/// input and output, which usually starts the program too (`wsl gdbserver -
/// /usr/bin/tar -tf sample.tar`). The engine runs it exactly as given, no
/// shell between.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugTarget {
    pub name: String,
    /// The program run first: a path, or a name found on the PATH.
    pub program: String,
    #[serde(default)]
    pub arguments: Vec<String>,
}

/// How long an engine profile's name may be.
const PROFILE_CHARS: usize = 32;

/// How a debug target runs a program, read from its command: the debug bar
/// and the chat's record of a run say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runs {
    /// The program's words as the target runs it, paths by their file
    /// names: "tar -tf sample.tar".
    pub line: String,
    /// "in WSL", "in QEMU", "over SSH", "on this computer".
    pub host: &'static str,
    /// The debug server: "gdbserver", "lldb-server", "its gdbstub", else the
    /// target's name.
    pub server: String,
}

impl DebugTarget {
    /// How it runs `program` (the binary's file name).
    pub fn runs(&self, program: &str) -> Runs {
        let file = |word: &str| -> String { word.rsplit(['/', '\\']).next().unwrap_or(word).to_owned() };
        let stem = |word: &str| -> String {
            let name = file(word).to_ascii_lowercase();
            name.strip_suffix(".exe").map_or(name.clone(), str::to_owned)
        };
        let words: Vec<&str> = std::iter::once(self.program.as_str()).chain(self.arguments.iter().map(String::as_str)).collect();
        let program_stem = stem(program);
        let line = match words.iter().position(|word| stem(word) == program_stem) {
            Some(at) => words[at..]
                .iter()
                .map(|word| if word.contains(['/', '\\']) { file(word) } else { (*word).to_owned() })
                .collect::<Vec<_>>()
                .join(" "),
            None => program.to_owned(),
        };
        let stems: Vec<String> = words.iter().map(|word| stem(word)).collect();
        let host = if stems.iter().any(|word| word == "wsl") {
            "in WSL"
        } else if stems.iter().any(|word| word.starts_with("qemu")) {
            "in QEMU"
        } else if stem(&self.program) == "ssh" {
            "over SSH"
        } else {
            "on this computer"
        };
        // `lldb-server gdbserver …` is lldb-server in its gdbserver mode.
        let server = if stems.iter().any(|word| word == "lldb-server") {
            "lldb-server".to_owned()
        } else if stems.iter().any(|word| word == "gdbserver") {
            "gdbserver".to_owned()
        } else if host == "in QEMU" {
            "its gdbstub".to_owned()
        } else {
            self.name.clone()
        };
        Runs { line, host, server }
    }

    /// The command as one line: what Settings shows under the name, and the
    /// request card shows. An argument with spaces is quoted.
    pub fn command_line(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.arguments)
            .map(|word| if word.is_empty() || word.contains(char::is_whitespace) { format!("\"{word}\"") } else { word.clone() })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The name the engine knows it by (1 to 32 of letters, digits, `.`,
    /// `_` and `-`): "WSL · gdbserver" is `WSL-gdbserver`.
    pub fn profile(&self) -> String {
        let mut profile = String::new();
        for c in self.name.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_') {
                profile.push(c);
            } else if !profile.is_empty() && !profile.ends_with('-') {
                profile.push('-');
            }
        }
        let profile: String = profile.trim_end_matches('-').chars().take(PROFILE_CHARS).collect();
        if profile.is_empty() { "target".to_owned() } else { profile.trim_end_matches('-').to_owned() }
    }
}

/// `text` as arguments: split at spaces, a double-quoted stretch one
/// argument.
pub fn split_arguments(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut word, mut quoted, mut started) = (String::new(), false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(word);
    }
    out
}

/// The debug targets the user added: the only way Dove starts a program.
pub fn debug_targets() -> Vec<DebugTarget> {
    store::get(ids::BINARY_DEBUG_TARGETS, None)
}

/// `program` as the engine runs it (an absolute path): a path as it is, a
/// bare name ("wsl") where the PATH (`path`) finds it, with the system's
/// extensions (`extensions`, Windows' PATHEXT) tried; `None` when nothing
/// is found.
fn on_path(program: &str, path: Option<&std::ffi::OsStr>, extensions: &[&str]) -> Option<String> {
    let given = Path::new(program);
    if given.is_absolute() {
        if given.is_file() {
            return Some(program.to_owned());
        }
        if given.extension().is_none() {
            return extensions
                .iter()
                .map(|extension| PathBuf::from(format!("{program}{extension}")))
                .find(|candidate| candidate.is_file())
                .map(|found| found.to_string_lossy().into_owned());
        }
        return None;
    }
    if given.components().count() > 1 {
        return None;
    }
    let found = path.into_iter().flat_map(std::env::split_paths).find_map(|dir| {
        std::iter::once(String::new())
            .chain(extensions.iter().map(|extension| (*extension).to_owned()))
            .map(|extension| dir.join(format!("{program}{extension}")))
            .find(|candidate| candidate.is_file())
    });
    found.map(|found| found.to_string_lossy().into_owned())
}

/// The targets as the engine's debug profiles: each under its profile name
/// (a second of one name numbered), its program found on the PATH. A target
/// whose program isn't on this computer is left out: the engine refuses
/// every profile it can't run, and would start no server at all.
fn engine_targets(targets: &[DebugTarget], path: Option<&std::ffi::OsStr>, extensions: &[&str]) -> Vec<dove_binary::DebugTarget> {
    let mut out: Vec<dove_binary::DebugTarget> = Vec::new();
    for target in targets {
        let Some(program) = on_path(target.program.trim(), path, extensions).filter(|_| !target.program.trim().is_empty()) else {
            log::warn!("debug target {:?}: {:?} is not on this computer", target.name, target.program);
            continue;
        };
        let base = target.profile();
        let mut name = base.clone();
        let mut n = 2;
        while out.iter().any(|known| known.name == name) {
            let suffix = format!("-{n}");
            name = format!("{}{suffix}", base.chars().take(PROFILE_CHARS - suffix.len()).collect::<String>());
            n += 1;
        }
        let command = std::iter::once(program).chain(target.arguments.iter().cloned()).collect();
        out.push(dove_binary::DebugTarget { name, command });
    }
    out
}

/// The tool an agent shows you a place in a binary with (`binary_show`,
/// `crate::binary::agent`).
const SHOW_TOOL: &str = "binary_show";

/// Whether `call` is an agent showing you a place in a binary: the chat
/// draws it as a card with the place's lines.
pub fn shows_a_place(call: &ToolCall) -> bool {
    call.title == SHOW_TOOL || call.title.strip_prefix(SHOW_TOOL).is_some_and(|rest| rest.starts_with(": "))
}

/// A place in a binary to ask an agent about (the Binary view's "Ask about
/// this function").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskPlace {
    /// The binary file.
    pub path: PathBuf,
    /// What the chip names: a function ("detect_encoding") or an address.
    pub name: SharedString,
    /// The line of the function's C (1-based): the chip says "line 10".
    pub line: Option<usize>,
    /// Without a line, the chip's words after the name ("cmp").
    pub detail: Option<SharedString>,
    /// The lines the agent gets: the C or the instructions, as shown.
    pub code: String,
    /// The code's language: "c" or "asm".
    pub language: &'static str,
}

/// The chip `place` is in a composer, and what the agent gets with it: the
/// binary named as the project names it (`root` relative).
fn place_quote(place: AskPlace, root: Option<&Path>) -> crate::panes::agent::code_context::Quote {
    use crate::panes::agent::code_context::{Excerpt, Quote, Source};
    let path = root
        .and_then(|root| place.path.strip_prefix(root).ok())
        .map_or_else(|| place.path.to_string_lossy().into_owned(), |path| path.to_string_lossy().replace('\\', "/"));
    let detail = match (place.line, place.detail) {
        (Some(line), _) => format!("line {line}"),
        (None, Some(detail)) => detail.to_string(),
        (None, None) => "the function".to_owned(),
    };
    let code = place.code.trim_end_matches('\n').to_owned();
    let first = place.line.unwrap_or(1);
    Quote {
        excerpt: Excerpt {
            path,
            first,
            last: first + code.lines().count().max(1) - 1,
            language: place.language.to_owned(),
            code,
            marked: None,
            labelled: false,
        },
        before: false,
        source: Source::Binary { name: place.name.to_string(), detail },
    }
}

/// Ask an agent about `place`: the agents panel of the view you are in
/// shows a new task's box holding the place's chip ("detect_encoding line
/// 10"), for you to say what to ask.
pub fn ask_about(place: AskPlace, window: &mut Window, cx: &mut App) {
    let root = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf());
    let quote = place_quote(place, root.as_deref());
    crate::panes::agents_panel::new_task_with_quote(quote, window, cx);
}

/// The `zword` server of an agent session: Zword's compact tools for the
/// session's project (and the inbox of files opened from elsewhere).
struct Zword;

impl BuiltinServer for Zword {
    fn name(&self) -> &str {
        "zword"
    }

    fn open(&self, project: &Path) -> BuiltinOpen {
        Box::pin(Engine::global().connect(Some(project), Tools::Compact))
    }
}

/// Give agent sessions started from now on (and the MCP listings of the
/// flow editor and the `/` menu) Zword's tools while "Agents can analyse
/// binaries" is on: at start, on each change of it and as a session starts.
pub fn register_agent_servers(_: &mut App) {
    let on = store::get::<bool>(ids::BINARY_AGENT_TOOLS, None);
    dove_agents::native::set_builtin_servers(if on { vec![Arc::new(Zword)] } else { Builtins::new() });
}

/// The engine settings as Zword's configuration, over `current` (what
/// tests and workers set stays).
fn engine_config(
    workers: u32,
    memory_mb: u64,
    symbol_path: &str,
    debug_targets: Vec<dove_binary::DebugTarget>,
    current: dove_binary::Config,
) -> dove_binary::Config {
    let symbol_path = symbol_path.trim();
    dove_binary::Config {
        workers: Some(workers.clamp(1, 16) as usize),
        worker_memory_mb: (memory_mb > 0).then_some(memory_mb),
        symbol_path: (!symbol_path.is_empty()).then(|| symbol_path.to_owned()),
        debug_targets,
        ..current
    }
}

/// Give the engine the settings: at start, and after each change of one.
/// A change lets the running servers go: the open binaries connect again,
/// to servers with it.
pub fn configure_engine(cx: &mut App) {
    let engine = Engine::global();
    let extensions = std::env::var("PATHEXT").unwrap_or_default();
    let extensions: Vec<&str> = extensions.split(';').filter(|extension| !extension.is_empty()).collect();
    let path = std::env::var_os("PATH");
    let changed = engine.configure(engine_config(
        store::get(ids::BINARY_WORKERS, None),
        store::get(ids::BINARY_WORKER_MEMORY, None),
        &store::get::<String>(ids::BINARY_SYMBOL_PATH, None),
        engine_targets(&debug_targets(), path.as_deref(), &extensions),
        engine.config(),
    ));
    if changed {
        for session in crate::binary::session::registry::sessions(cx) {
            session.update(cx, |session, cx| session.reconnect(cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_place_asked_about_reaches_the_agent_and_reads_back_as_its_chip() {
        use crate::panes::agent::{code_context, composer::quote_chip};
        let root = std::env::temp_dir().join("project");
        let place = AskPlace {
            path: root.join("bin").join("notepad.exe"),
            name: "detect_encoding".into(),
            line: Some(10),
            detail: None,
            code: "if (v2 == 0xffffffffffffffff) {\n".into(),
            language: "c",
        };
        let quote = place_quote(place, Some(&root));
        let chip = quote_chip(&quote);
        assert_eq!(
            (chip.0.as_str(), chip.1.as_str(), chip.2),
            ("detect_encoding", "line 10", Some(gpui_kit::assets::IconName::SquareFunction))
        );
        let sent = code_context::with_quotes("Why this check?".into(), std::slice::from_ref(&quote));
        assert!(sent.contains("`detect_encoding` (line 10) in the binary `bin/notepad.exe`:"), "{sent}");
        let (said, quotes) = code_context::sent(&sent);
        assert_eq!((said.as_str(), quotes), ("Why this check?", vec![quote]), "the chat shows the chip again");
        let instruction = AskPlace {
            path: PathBuf::from("/elsewhere/a.dll"),
            name: "0x14000ca62".into(),
            line: None,
            detail: Some("cmp".into()),
            code: "cmp rax, -1".into(),
            language: "asm",
        };
        let quote = place_quote(instruction, Some(&root));
        assert_eq!((quote_chip(&quote).1.as_str(), quote.excerpt.path.as_str()), ("cmp", "/elsewhere/a.dll"));
        let (_, quotes) = code_context::sent(&code_context::with_quotes(String::new(), std::slice::from_ref(&quote)));
        assert_eq!(quotes, [quote]);
    }

    #[test]
    fn debug_targets_become_the_engines_profiles() {
        let target = |name: &str, program: &str, arguments: &str| DebugTarget {
            name: name.into(),
            program: program.into(),
            arguments: split_arguments(arguments),
        };
        let wsl = target("WSL · gdbserver", "wsl", "gdbserver - /usr/bin/tar -tf \"my sample.tar\"");
        assert_eq!(wsl.arguments, ["gdbserver", "-", "/usr/bin/tar", "-tf", "my sample.tar"]);
        assert_eq!(wsl.command_line(), "wsl gdbserver - /usr/bin/tar -tf \"my sample.tar\"");
        assert_eq!(wsl.profile(), "WSL-gdbserver");
        assert_eq!(target("QEMU · arm64 board", "qemu", "").profile(), "QEMU-arm64-board");
        assert_eq!(target("· ·", "x", "").profile(), "target");
        assert_eq!(target(&"a".repeat(40), "x", "").profile().len(), 32);
        // The PATH finds a bare program, with Windows' extensions.
        let dir = std::env::temp_dir().join(format!("dove-debug-targets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("wsl.exe"), b"").unwrap();
        let path = std::env::join_paths([dir.clone()]).unwrap();
        let missing = target("QEMU · arm64 board", "qemu-system-aarch64", "-M virt");
        let profiles = engine_targets(&[wsl.clone(), wsl.clone(), target("Nothing", " ", ""), missing], Some(&path), &[".exe"]);
        assert_eq!(
            profiles.iter().map(|profile| profile.name.as_str()).collect::<Vec<_>>(),
            ["WSL-gdbserver", "WSL-gdbserver-2"],
            "no program, or one not on this computer: no profile (the engine would refuse them all)"
        );
        assert_eq!(profiles[0].command[0], dir.join("wsl.exe").to_string_lossy());
        assert_eq!(&profiles[0].command[1..], wsl.arguments.as_slice());
        let absolute_path = dir.join("gdbserver");
        std::fs::write(&absolute_path, b"").unwrap();
        let absolute = absolute_path.to_string_lossy().into_owned();
        assert_eq!(on_path(&absolute, Some(&path), &[".exe"]), Some(absolute), "an existing absolute path stays as given");
        let missing_abs = dir.join("missing-gdbserver").to_string_lossy().into_owned();
        assert_eq!(on_path(&missing_abs, Some(&path), &[".exe"]), None, "a nonexistent absolute path is omitted");
        assert_eq!(on_path("missing", Some(&path), &[".exe"]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn engine_settings_become_zwords_configuration() {
        let current = dove_binary::Config { in_process: true, worker_program: Some(PathBuf::from("worker")), ..Default::default() };
        let config = engine_config(40, 0, "  ", Vec::new(), current.clone());
        assert_eq!((config.workers, config.worker_memory_mb, config.symbol_path), (Some(16), None, None), "automatic memory, no path");
        let config = engine_config(2, 2048, " srv*C:\\symbols*https://msdl.microsoft.com/download/symbols ", Vec::new(), current);
        assert_eq!(config.workers, Some(2));
        assert_eq!(config.worker_memory_mb, Some(2048));
        assert_eq!(config.symbol_path.as_deref(), Some("srv*C:\\symbols*https://msdl.microsoft.com/download/symbols"));
        assert!(config.in_process && config.worker_program.is_some(), "what was set elsewhere stays");
    }
}
