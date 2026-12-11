//! The shells on this machine: which there are, the default, a login environment (apps the desktop started: launchd on macOS, a desktop entry on Linux), and WSL distros.

use std::path::{Path, PathBuf};

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(unix)]
mod login;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(all(unix, not(target_os = "macos")))]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// A shell a terminal can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// What the user calls it: "PowerShell", "Git Bash", "WSL · Ubuntu", "zsh".
    pub name: String,
    pub program: PathBuf,
    /// The arguments that start it interactively (`-l` for a login shell).
    pub args: Vec<String>,
}

/// Whether bash here is Git for Windows' (MSYS): it turns `/x`-looking
/// arguments into Windows paths, spells `C:\` as `/c/` and has a `/tmp` of
/// its own.
pub const MSYS: bool = cfg!(windows);

/// The shells a terminal can start, the default first: PowerShell, Command
/// Prompt, Git Bash and each WSL distro on Windows; `/etc/shells` and the
/// usual zsh, bash, fish and nu elsewhere.
pub fn list() -> Vec<Shell> {
    let default = default();
    let mut found = imp::list();
    if let Some(ix) = found.iter().position(|shell| crate::paths::same_text(stem(&shell.program), stem(&default.program))) {
        let shell = found.remove(ix);
        found.insert(0, shell);
    }
    found
}

/// The user's default interactive shell: PowerShell 7 (`pwsh`), then
/// Windows PowerShell, then `%COMSPEC%` on Windows; `$SHELL` as a login
/// shell elsewhere (the account's shell when it isn't set, then `/bin/sh`).
pub fn default() -> Shell {
    imp::default()
}

/// A bash for running command lines: Git for Windows' on Windows (never
/// `System32\bash.exe`, which is WSL and sees another file system), `None`
/// without Git; `bash` on `PATH`, else `/bin/sh`, elsewhere.
pub fn bash() -> Option<PathBuf> {
    imp::bash()
}

/// PowerShell: `pwsh`, then Windows PowerShell (found under `%SystemRoot%`
/// when `PATH` lacks it); `pwsh` on `PATH` elsewhere.
pub fn powershell() -> Option<PathBuf> {
    crate::paths::which("pwsh").or_else(imp::windows_powershell)
}

/// The history file of the shell `program` runs: PSReadLine's for
/// PowerShell, `~/.zsh_history`, fish's, else `~/.bash_history`.
pub fn history_file(program: &Path) -> Option<PathBuf> {
    let home = crate::paths::home_dir()?;
    Some(match stem(program).to_ascii_lowercase().as_str() {
        "pwsh" | "powershell" => imp::powershell_history(&home)?,
        "zsh" => home.join(".zsh_history"),
        "fish" => home.join(".local").join("share").join("fish").join("fish_history"),
        _ => home.join(".bash_history"),
    })
}

/// PSReadLine's history in the XDG data folder, where `pwsh` keeps it off
/// Windows.
#[cfg(unix)]
fn unix_powershell_history(home: &Path) -> PathBuf {
    home.join(".local").join("share").join("powershell").join("PSReadLine").join("ConsoleHost_history.txt")
}

/// A dove opened from Finder, the Dock or Spotlight is started by launchd
/// and gets launchd's environment: `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin`,
/// so cargo, language servers, node and everything Homebrew or a version
/// manager installs would be missing from dove, its terminals and its
/// agents. On Linux a dove started from the desktop gets the session's
/// environment, without what the shell's rc files add (nvm, pyenv, asdf,
/// mise). Such a launch takes the environment the user's login shell sets
/// up instead (the one it started with stays when the shell fails). A dove
/// started from a terminal keeps the terminal's; Windows desktops hand an
/// app the user's environment: nothing changes there.
///
/// Call it first thing in `main`, before any thread starts: it changes the
/// process environment.
pub fn adopt_login_env() {
    imp::adopt_login_env();
}

/// If [`adopt_login_env`] loaded a stale cached login environment on Unix,
/// refresh the cache asynchronously on a background thread. Call only once the
/// process has committed to running (after `--help`, `--version`, and
/// single-instance handoff checks) so short-lived CLI invocations never orphan
/// a login shell.
pub fn refresh_login_env_if_stale() {
    #[cfg(unix)]
    login::refresh_if_stale();
}

/// Whether a Linux dove was started from the desktop rather than from a
/// terminal: no terminal on its standard input, and no `TERM` (every
/// terminal sets it, and `dove .` hands it on).
#[cfg(any(all(unix, not(target_os = "macos")), all(unix, test)))]
fn desktop_launch(stdin_is_terminal: bool, term: Option<&std::ffi::OsStr>) -> bool {
    !stdin_is_terminal && term.is_none_or(|term| term.is_empty())
}

/// A WSL distro's state column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WslState {
    Running,
    Stopped,
    /// Installing, Converting, Uninstalling, or a localized word.
    Other(String),
}

/// One row of `wsl -l -v`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WslDistro {
    pub name: String,
    pub state: WslState,
    /// WSL version, 1 or 2.
    pub version: u8,
    /// The `*` default distro.
    pub default: bool,
}

/// The installed WSL distros: none when WSL isn't installed (or fails), and
/// always none off Windows.
pub fn wsl_distros() -> Vec<WslDistro> {
    imp::wsl_distros()
}

/// The Linux home folder of WSL distro `distro`'s default user
/// (`/home/me`); `None` when it can't be asked, and always off Windows.
pub fn wsl_home(distro: &str) -> Option<String> {
    imp::wsl_home(distro)
}

fn stem(program: &Path) -> String {
    program.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The shells `/etc/shells` (`text`) lists: absolute paths, comments and
/// blank lines skipped, each program name once.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_etc_shells(text: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| line.starts_with('/')) {
        let path = PathBuf::from(line);
        if !found.iter().any(|seen| seen.file_name() == path.file_name()) {
            found.push(path);
        }
    }
    found
}

/// `$SHELL` as a login shell; the account's shell when it isn't set, then
/// `/bin/sh`.
#[cfg(unix)]
fn unix_default() -> Shell {
    let program = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .map(PathBuf::from)
        .or_else(account_shell)
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    Shell { name: stem(&program), program, args: vec!["-l".into()] }
}

/// The login shell the user database gives this account.
#[cfg(unix)]
fn account_shell() -> Option<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt as _};
    // SAFETY: `passwd` is plain data; all zeroes is a valid value.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `entry` and `buffer` outlive the call; on success `found`
    // points at `entry`, whose strings live in `buffer`.
    let code = unsafe { libc::getpwuid_r(libc::getuid(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
    if code != 0 || found.is_null() || entry.pw_shell.is_null() {
        return None;
    }
    // SAFETY: `pw_shell` is a NUL-terminated string inside `buffer`.
    let shell = unsafe { CStr::from_ptr(entry.pw_shell) };
    let path = Path::new(std::ffi::OsStr::from_bytes(shell.to_bytes()));
    path.is_absolute().then(|| path.to_path_buf())
}

/// `bash` on `PATH`, else `/bin/sh`.
#[cfg(unix)]
fn unix_bash() -> PathBuf {
    crate::paths::which("bash").unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// The unix shells: those `/etc/shells` lists that exist, then zsh, bash,
/// fish and nu from `PATH` or Homebrew when it lacks them, each a login
/// shell named by its program.
#[cfg(unix)]
fn unix_list(etc_shells: &str) -> Vec<Shell> {
    let mut programs: Vec<PathBuf> = parse_etc_shells(etc_shells).into_iter().filter(|path| path.is_file()).collect();
    for name in ["zsh", "bash", "fish", "nu"] {
        if programs.iter().any(|path| path.file_name().is_some_and(|file| file == name)) {
            continue;
        }
        let homebrew = ["/opt/homebrew/bin", "/usr/local/bin"].map(Path::new);
        if let Some(path) = crate::paths::which(name).or_else(|| crate::paths::which_in(name, homebrew)) {
            programs.push(path);
        }
    }
    programs.into_iter().map(|program| Shell { name: stem(&program), program, args: vec!["-l".into()] }).collect()
}

/// `wsl.exe` output as text: UTF-16LE (older WSL, or without `WSL_UTF8`),
/// else UTF-8.
#[cfg_attr(not(windows), allow(dead_code))]
fn decode_wsl(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() >= 2
            && bytes.len().is_multiple_of(2)
            && bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() * 2 >= bytes.len() / 2);
    if !utf16 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let text = String::from_utf16_lossy(&units);
    text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text)
}

/// The rows of `wsl -l -v` output. The header (localized) is the first
/// non-empty line; each row is `[*] NAME STATE VERSION`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_wsl_list(text: &str) -> Vec<WslDistro> {
    text.lines()
        .map(|line| line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\0'))
        .filter(|line| !line.is_empty())
        .skip(1)
        .filter_map(|line| {
            let (default, rest) = match line.strip_prefix('*') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, line),
            };
            let mut words: Vec<&str> = rest.split_whitespace().collect();
            let version = words.pop()?.parse::<u8>().ok()?;
            let state = words.pop()?;
            // Distro names have no spaces; anything left over is the name.
            let name = words.join(" ");
            if name.is_empty() {
                return None;
            }
            let state = match state {
                "Running" => WslState::Running,
                "Stopped" => WslState::Stopped,
                other => WslState::Other(other.to_string()),
            };
            Some(WslDistro { name, state, version, default })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etc_shells_lists_each_program_once() {
        let text = "# List of acceptable shells for chpass(1).\n\n/bin/bash\n/bin/csh\n/bin/zsh\n  /usr/bin/zsh\n/opt/homebrew/bin/fish\nnot-a-path\n";
        let shells = parse_etc_shells(text);
        assert_eq!(shells, ["/bin/bash", "/bin/csh", "/bin/zsh", "/opt/homebrew/bin/fish"].map(PathBuf::from));
        assert!(parse_etc_shells("").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unix_shells_are_login_shells_named_by_program() {
        let shells = unix_list("/bin/sh\n/no/such/shell\n");
        assert_eq!(shells[0], Shell { name: "sh".into(), program: "/bin/sh".into(), args: vec!["-l".into()] });
        assert!(shells.iter().all(|shell| shell.program.is_file() && shell.args == ["-l"]));
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    const LIST: &str = "  NAME              STATE           VERSION\r\n\
                        * Ubuntu-24.04      Running         2\r\n  \
                        Debian            Stopped         2\r\n  \
                        docker-desktop    Installing      2\r\n  \
                        legacy            Stopped         1\r\n";

    #[test]
    fn wsl_lists_names_states_versions_and_the_default() {
        let distros = parse_wsl_list(LIST);
        assert_eq!(distros.len(), 4);
        assert_eq!(distros[0], WslDistro { name: "Ubuntu-24.04".into(), state: WslState::Running, version: 2, default: true });
        assert_eq!(distros[1].state, WslState::Stopped);
        assert!(!distros[1].default);
        assert_eq!(distros[2].state, WslState::Other("Installing".into()));
        assert_eq!(distros[3].version, 1);
    }

    #[test]
    fn wsl_output_decodes_as_utf16_with_and_without_bom() {
        let bytes = utf16(LIST);
        assert_eq!(parse_wsl_list(&decode_wsl(&bytes)).len(), 4);
        let mut bom = vec![0xFF, 0xFE];
        bom.extend(utf16(LIST));
        assert_eq!(parse_wsl_list(&decode_wsl(&bom))[0].name, "Ubuntu-24.04");
        assert_eq!(parse_wsl_list(&decode_wsl(LIST.as_bytes())).len(), 4);
    }

    #[test]
    fn a_localized_wsl_header_and_nul_padding_are_ignored() {
        let text = "  NOM      ÉTAT       VERSION\0\r\n* Ubuntu   Arrêté     2\0\r\n\0";
        let distros = parse_wsl_list(text);
        assert_eq!(distros.len(), 1);
        assert_eq!(distros[0].name, "Ubuntu");
        assert_eq!(distros[0].state, WslState::Other("Arrêté".into()));
    }

    #[test]
    fn wsl_errors_and_help_text_list_nothing() {
        assert!(parse_wsl_list("Windows Subsystem for Linux has no installed distributions.\r\n").is_empty());
        assert!(parse_wsl_list("").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn installed_wsl_distros_parse() {
        for distro in wsl_distros() {
            assert!(!distro.name.is_empty());
            assert!(distro.version == 1 || distro.version == 2);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_dove_the_desktop_started_takes_the_login_shells_environment() {
        use std::ffi::OsStr;
        assert!(desktop_launch(false, None));
        assert!(desktop_launch(false, Some(OsStr::new(""))));
        // `dove .` from a terminal: started apart, without a terminal on its
        // input, but with the terminal's TERM.
        assert!(!desktop_launch(false, Some(OsStr::new("xterm-256color"))));
        assert!(!desktop_launch(true, None));
    }
}
