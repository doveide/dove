//! Settings › Terminal, read where terminals are made and shown: the
//! options every view gets, its font, the extra environment, where a new
//! terminal starts, agents' terminals, and whether a command still runs in
//! a shell (for "Ask before closing a terminal that is still running").

use std::{collections::HashMap, path::Path, time::Duration};

use dove_os::process::Foreground;
use dove_terminal::{TerminalCursor, TerminalOptions};
use gpui_kit::*;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::{settings::store, theme::Tokens};

/// What every terminal view does: scrollback, cursor, copying a
/// selection, Ctrl+click on links.
pub(crate) fn options() -> TerminalOptions {
    let cursor = match store::get::<String>("terminal.cursor", None).as_str() {
        "bar" => TerminalCursor::Bar,
        "underline" => TerminalCursor::Underline,
        _ => TerminalCursor::Block,
    };
    TerminalOptions {
        scrollback: store::get::<u64>("terminal.scrollback", None).clamp(100, 100_000) as usize,
        cursor,
        copy_on_select: store::get("terminal.copy_on_select", None),
        open_links: store::get("terminal.open_links", None),
    }
}

/// The terminal's font family: the chosen one, or the code font.
pub(crate) fn font(t: &Tokens) -> SharedString {
    let chosen: String = store::get("terminal.font", None);
    if chosen.is_empty() { t.mono_font.clone() } else { chosen.into() }
}

/// Settings › Terminal › Extra environment as `NAME=value` lines, the
/// malformed ones (no name) left out.
pub(crate) fn env_pairs(lines: &[String]) -> Vec<(String, String)> {
    lines
        .iter()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            let name = name.trim();
            (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

/// The extra environment every terminal and agent command gets.
pub(crate) fn env() -> HashMap<String, String> {
    env_pairs(&store::get::<Vec<String>>("terminal.env", None)).into_iter().collect()
}

/// Gives the agents' commands and services the extra environment, now and
/// whenever the settings change.
pub(crate) fn init(cx: &mut App) {
    let share = |_: &mut App| {
        dove_agent::tools::bash::set_user_env(env_pairs(&store::get::<Vec<String>>("terminal.env", None)));
    };
    share(cx);
    cx.observe_global::<store::Changed>(share).detach();
}

/// Where a new terminal starts (Settings › Terminal › Start in): the
/// project folder, the open file's folder, or home.
pub(crate) fn start_in(root: &Path, open_file: Option<&Path>) -> std::path::PathBuf {
    match store::get::<String>("terminal.start_in", Some(root)).as_str() {
        "file" => open_file.and_then(Path::parent).filter(|dir| dir.is_dir()).unwrap_or(root).to_path_buf(),
        "home" => dove_os::paths::home_dir().filter(|home| home.is_dir()).unwrap_or_else(|| root.to_path_buf()),
        _ => root.to_path_buf(),
    }
}

/// Whether an agent's service opens a tab in the bottom panel (else only
/// Run › Background lists it).
pub(crate) fn agents_as_tabs() -> bool {
    store::get::<String>("terminal.agents.show", None) != "run"
}

/// How long an agent's terminal stays after its run ended; `None`: until
/// you close it.
pub(crate) fn keep_agents() -> Option<Duration> {
    keep_for(&store::get::<String>("terminal.agents.keep", None))
}

fn keep_for(choice: &str) -> Option<Duration> {
    match choice {
        "never" => None,
        "10m" => Some(Duration::from_secs(10 * 60)),
        "1d" => Some(Duration::from_secs(24 * 60 * 60)),
        _ => Some(Duration::from_secs(60 * 60)),
    }
}

/// Whether closing a terminal that still runs a command asks first.
pub(crate) fn ask_before_close() -> bool {
    store::get("terminal.confirm_close", None)
}

/// The shell behind a terminal, to look under for a command it runs.
pub(crate) enum ShellProcess {
    /// A PTY of the view's own.
    Pid(u32),
    /// A daemon block: its program, started at Unix ms.
    Block { program: String, started_ms: u64 },
}

/// Console hosts Windows puts under a console program; not a command.
const CONSOLE_HOSTS: &[&str] = &["conhost.exe", "openconsole.exe"];

/// What a shell is doing, for the question before closing it.
pub(crate) enum Busy {
    /// It waits at its prompt.
    Idle,
    /// It runs this command.
    Command(String),
    /// Not known (no command of its own found, as when PowerShell runs a
    /// built-in): the cursor's row tells ([`at_prompt`]).
    Unknown,
}

/// What `shell` is doing: on macOS and Linux, whether a command holds its
/// terminal (helpers its prompt starts, like gitstatusd, and background jobs
/// don't); elsewhere, the name of a command running under it (a process
/// whose parent it is). Blocking: reads the process table.
pub(crate) fn running_command(shell: &ShellProcess) -> Busy {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, ProcessRefreshKind::new());
    let pid = match shell {
        ShellProcess::Pid(pid) => Some(Pid::from_u32(*pid)),
        ShellProcess::Block { program, started_ms } => Path::new(program).file_stem().and_then(|stem| {
            let stem = stem.to_string_lossy().to_lowercase();
            let started = started_ms / 1000;
            // The daemon's shell: the program's name, under a dove, started
            // when the block was.
            system
                .processes()
                .iter()
                .filter(|(_, process)| {
                    Path::new(process.name()).file_stem().is_some_and(|name| name.to_string_lossy().to_lowercase() == stem)
                        && process.start_time().abs_diff(started) <= 3
                        && process
                            .parent()
                            .and_then(|parent| system.process(parent))
                            .is_some_and(|parent| parent.name().to_string_lossy().to_lowercase().starts_with("dove"))
                })
                .min_by_key(|(_, process)| process.start_time().abs_diff(started))
                .map(|(pid, _)| *pid)
        }),
    };
    let Some(pid) = pid else { return Busy::Unknown };
    match dove_os::process::foreground(pid.as_u32()) {
        Some(Foreground::Shell) => return Busy::Idle,
        Some(Foreground::Job(leader)) => {
            let name = system.process(Pid::from_u32(leader)).map(|process| process.name().to_string_lossy().into_owned());
            return Busy::Command(name.unwrap_or_else(|| "A command".to_string()));
        }
        None => {}
    }
    system
        .processes()
        .values()
        .filter(|process| process.parent() == Some(pid))
        .map(|process| process.name().to_string_lossy().into_owned())
        .find(|name| !CONSOLE_HOSTS.contains(&name.to_lowercase().as_str()))
        .map_or(Busy::Unknown, Busy::Command)
}

/// The characters shells end their prompts with: PowerShell and cmd `>`,
/// bash `$` (`#` for root), zsh `%`, starship `❯`.
const PROMPT_ENDS: &[char] = &['>', '$', '#', '%', '❯', '»', 'λ'];

/// Whether the cursor's row (`line`, up to the cursor) shows a shell
/// waiting for a command: a prompt, maybe with something typed after it. A
/// shell busy with a built-in (PowerShell's `Start-Sleep`) runs no command
/// of its own to find, and leaves the cursor on a row without one.
pub(crate) fn at_prompt(line: &str) -> bool {
    line.char_indices().any(|(at, c)| {
        PROMPT_ENDS.contains(&c) && line[at + c.len_utf8()..].chars().next().is_none_or(|next| next == ' ')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn environment_lines_need_a_name_and_an_equals_sign() {
        let lines: Vec<String> =
            ["RUST_LOG=debug", "EMPTY=", "=nameless", "no equals", "A B=1", " PATH_EXTRA = x=y"].map(String::from).to_vec();
        assert_eq!(
            env_pairs(&lines),
            vec![
                ("RUST_LOG".into(), "debug".into()),
                ("EMPTY".into(), String::new()),
                ("PATH_EXTRA".into(), " x=y".into()),
            ]
        );
    }

    #[test]
    fn agents_terminals_stay_as_chosen() {
        assert_eq!(keep_for("never"), None);
        assert_eq!(keep_for("10m"), Some(Duration::from_secs(600)));
        assert_eq!(keep_for("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(keep_for("1d"), Some(Duration::from_secs(86_400)));
    }

    #[test]
    fn a_prompt_means_the_shell_waits() {
        for line in ["PS C:\\dev\\dove>", "PS C:\\dev> git sta", "C:\\dev>", "me@box:~/dove$", "me@box ~ % ls", "❯"] {
            assert!(at_prompt(line), "{line}");
        }
        // A command running: the cursor on an empty row, or after output.
        for line in ["", "Downloading crates", "a->b", "50 %done"] {
            assert!(!at_prompt(line), "{line}");
        }
    }
}
