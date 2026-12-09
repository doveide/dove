//! What the bottom panel's + offers and its "no terminals" cover suggests:
//! the shells this machine has (the default first), and the commands run
//! most often in the default shell's history.

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::SharedString;

use crate::settings::TerminalShell;

/// A shell a terminal can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shell {
    /// "PowerShell", "Git Bash", "WSL · Ubuntu", "zsh".
    pub name: SharedString,
    pub program: String,
    pub args: Vec<String>,
}

/// The shells found; `None` until the search is done.
static SHELLS: Mutex<Option<Vec<Shell>>> = Mutex::new(None);
static SEARCHED: AtomicBool = AtomicBool::new(false);

/// Look for the shells in the background, once; [`shells`] has them when
/// that is done.
pub(crate) fn warm_up_shells() {
    if !SEARCHED.swap(true, Ordering::Relaxed) {
        let _ = std::thread::Builder::new().name("dove-shells".into()).spawn(|| {
            let found = find_shells();
            *SHELLS.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
        });
    }
}

/// The shells found, in the order found (the system's default first);
/// empty until [`warm_up_shells`] has finished looking.
pub(crate) fn shells_found() -> Vec<Shell> {
    warm_up_shells();
    SHELLS.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
}

/// The name the + menu gives the shell whose program is `stem` ("cmd" →
/// "Command Prompt"); `None` while the search runs or for a shell it
/// didn't find.
pub(crate) fn display_name(stem: &str) -> Option<SharedString> {
    warm_up_shells();
    let found = SHELLS.lock().unwrap_or_else(PoisonError::into_inner);
    found
        .as_ref()?
        .iter()
        .find(|shell| Path::new(&shell.program).file_stem().is_some_and(|name| name.eq_ignore_ascii_case(stem)))
        .map(|shell| shell.name.clone())
}

/// The shells found, the default first (the one chosen in Settings ›
/// Terminal, else the system's).
pub(crate) fn shells() -> Vec<Shell> {
    let mut shells = shells_found();
    if let Some(chosen) = chosen() {
        default_first(&mut shells, &chosen);
    }
    shells
}

/// The shell new terminals run (Settings › Terminal › Shell); `None`: the
/// system's default.
fn chosen() -> Option<TerminalShell> {
    crate::settings::store::get("terminal.shell", None)
}

/// What a new terminal on this PC runs: the chosen shell while it is still
/// installed (a bare `cmd.exe` is looked for in PATH), else the system's
/// default.
pub(crate) fn default_command() -> (String, Vec<String>) {
    chosen()
        .and_then(|shell| {
            let program = if Path::new(&shell.program).is_file() {
                shell.program
            } else {
                dove_os::paths::which(&shell.program)?.to_string_lossy().into_owned()
            };
            Some((program, shell.args))
        })
        .unwrap_or_else(|| {
            let shell = dove_os::shells::default();
            (shell.program.to_string_lossy().into_owned(), shell.args)
        })
}

/// Moves the chosen shell to the front of `shells`, the others keeping
/// their order; a chosen shell no longer found changes nothing.
fn default_first(shells: &mut [Shell], chosen: &TerminalShell) {
    if let Some(ix) = shells.iter().position(|shell| shell.program == chosen.program && shell.args == chosen.args) {
        shells[..=ix].rotate_right(1);
    }
}

/// This machine's shells (`dove_os::shells::list`), the default first.
fn find_shells() -> Vec<Shell> {
    dove_os::shells::list()
        .into_iter()
        .map(|shell| Shell { name: shell.name.into(), program: shell.program.to_string_lossy().into_owned(), args: shell.args })
        .collect()
}

fn stem(program: &str) -> String {
    Path::new(program).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

/// What the starting shell reads first, for "Taking longer than usual".
pub(crate) fn startup_file(shell: &str) -> &'static str {
    match stem(shell).to_ascii_lowercase().as_str() {
        "zsh" => "~/.zshrc",
        "bash" => "~/.bashrc",
        "fish" => "~/.config/fish/config.fish",
        "pwsh" | "powershell" => "your PowerShell profile",
        _ => "its startup files",
    }
}

/// How long the history is trusted before it is read again.
const HISTORY_FRESH: Duration = Duration::from_secs(30);

static HISTORY: Mutex<Option<(Instant, Vec<SharedString>)>> = Mutex::new(None);

/// The commands run most often in the default shell (from its history
/// file), most frequent first, at most `count`.
pub(crate) fn frequent_commands(count: usize) -> Vec<SharedString> {
    let mut cached = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, commands)) = cached.as_ref()
        && at.elapsed() < HISTORY_FRESH
    {
        return commands.iter().take(count).cloned().collect();
    }
    let (default, _) = default_command();
    let commands = dove_os::shells::history_file(Path::new(&default))
        .and_then(|path| std::fs::read(path).ok())
        .map(|bytes| most_frequent(&String::from_utf8_lossy(&bytes), 8))
        .unwrap_or_default();
    *cached = Some((Instant::now(), commands.clone()));
    commands.into_iter().take(count).collect()
}

/// Commands worth offering: not a bare `cd`, `ls`, `clear` or `exit`.
fn worth_offering(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or_default();
    command.len() >= 6 && !matches!(first, "cd" | "ls" | "dir" | "clear" | "cls" | "exit" | "pwd")
}

/// The `limit` most frequent commands of a history file's last 2000
/// entries, ties going to the more recent.
fn most_frequent(history: &str, limit: usize) -> Vec<SharedString> {
    // fish keeps a command on each `- cmd: ` line and its time and paths on
    // the lines below it.
    let fish = history.lines().any(|line| line.starts_with("- cmd: "));
    let entries: Vec<&str> = history
        .lines()
        .filter(|line| !fish || line.starts_with("- cmd: "))
        // zsh's extended history: `: 1700000000:0;cargo test`; fish's YAML.
        .map(|line| line.split_once(';').filter(|_| line.starts_with(": ")).map_or(line, |(_, command)| command))
        .map(|line| line.strip_prefix("- cmd: ").unwrap_or(line))
        .map(str::trim)
        .filter(|line| worth_offering(line))
        .collect();
    let recent = &entries[entries.len().saturating_sub(2000)..];
    let mut seen: HashMap<&str, (usize, usize)> = HashMap::new();
    for (ix, command) in recent.iter().enumerate() {
        let entry = seen.entry(command).or_insert((0, ix));
        entry.0 += 1;
        entry.1 = ix;
    }
    let mut ranked: Vec<(&str, (usize, usize))> = seen.into_iter().collect();
    ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)));
    ranked.into_iter().take(limit).map(|(command, _)| SharedString::from(command.to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(name: &str, program: &str, args: &[&str]) -> Shell {
        Shell { name: name.to_string().into(), program: program.into(), args: args.iter().map(|arg| arg.to_string()).collect() }
    }

    #[test]
    fn the_chosen_shell_comes_first_and_the_rest_keep_their_order() {
        let mut shells = vec![
            shell("PowerShell", "pwsh.exe", &[]),
            shell("WSL · Ubuntu", "wsl.exe", &["-d", "Ubuntu"]),
            shell("WSL · Debian", "wsl.exe", &["-d", "Debian"]),
        ];
        let debian = TerminalShell { program: "wsl.exe".into(), args: vec!["-d".into(), "Debian".into()] };
        default_first(&mut shells, &debian);
        let names: Vec<&str> = shells.iter().map(|shell| shell.name.as_ref()).collect();
        assert_eq!(names, ["WSL · Debian", "PowerShell", "WSL · Ubuntu"]);
    }

    #[test]
    fn a_chosen_shell_no_longer_installed_changes_nothing() {
        let mut shells = vec![shell("PowerShell", "pwsh.exe", &[]), shell("Git Bash", "bash.exe", &[])];
        default_first(&mut shells, &TerminalShell { program: "fish".into(), args: Vec::new() });
        assert_eq!(shells[0].name.as_ref(), "PowerShell");
    }

    #[test]
    fn the_most_run_command_comes_first_and_trivia_is_skipped() {
        let history = "cargo test -p dove-git\nls\ncargo run\ncargo test -p dove-git\ncd crates\ncargo run\ncargo test -p dove-git\n";
        assert_eq!(most_frequent(history, 2), vec![SharedString::from("cargo test -p dove-git"), "cargo run".into()]);
    }

    #[test]
    fn zsh_extended_history_is_read_as_commands() {
        let history = ": 1700000000:0;cargo check\n: 1700000001:0;cargo check\n: 1700000002:0;git status\n";
        assert_eq!(most_frequent(history, 1), vec![SharedString::from("cargo check")]);
    }

    #[test]
    fn a_tie_goes_to_the_one_run_last() {
        let history = "cargo build\ncargo clippy\n";
        assert_eq!(most_frequent(history, 1), vec![SharedString::from("cargo clippy")]);
    }

    #[test]
    fn startup_files_by_shell() {
        assert_eq!(startup_file("/bin/zsh"), "~/.zshrc");
        assert_eq!(startup_file("/opt/microsoft/powershell/7/pwsh"), "your PowerShell profile");
        if cfg!(windows) {
            assert_eq!(startup_file(r"C:\Program Files\PowerShell\7\pwsh.exe"), "your PowerShell profile");
        }
        assert_eq!(startup_file("/usr/bin/nu"), "its startup files");
    }

    #[test]
    fn fish_history_offers_only_its_commands() {
        let history = "- cmd: cargo test\n  when: 1700000000\n  paths:\n    - src/main.rs\n- cmd: cargo test\n  when: 1700000001\n";
        assert_eq!(most_frequent(history, 8), vec![SharedString::from("cargo test")]);
    }
}
