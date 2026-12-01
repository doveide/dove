//! The shell commands run in, chosen once per process.
//!
//! Windows prefers Git for Windows' bash (models write bash far more reliably
//! than PowerShell) and never picks `System32\bash.exe`, which is WSL and runs
//! in a different filesystem. Without Git it falls back to PowerShell.

#[cfg(windows)]
use std::path::Path;
use std::{
    env,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{LazyLock, Once},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    /// bash or a POSIX sh: `-c <line>`.
    Bash,
    /// pwsh or Windows PowerShell: `-Command <line>`.
    PowerShell,
}

#[derive(Clone, Debug)]
pub struct Shell {
    pub program: PathBuf,
    pub kind: ShellKind,
}

/// Makes PowerShell decode native programs' output, and write its own, as
/// UTF-8 (both default to the console's legacy code page).
const POWERSHELL_UTF8: &str = "try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false } catch {}; \
     $OutputEncoding = New-Object System.Text.UTF8Encoding $false; ";

static SHELL: LazyLock<Shell> = LazyLock::new(detect);

/// The shell for this process (detected on first use).
pub fn shell() -> &'static Shell {
    &SHELL
}

impl Shell {
    /// The arguments that run `line`.
    pub(crate) fn args(&self, line: &str) -> Vec<String> {
        match self.kind {
            ShellKind::Bash => vec!["-c".to_owned(), line.to_owned()],
            ShellKind::PowerShell => ["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
                .into_iter()
                .map(str::to_owned)
                .chain([format!("{POWERSHELL_UTF8}{line}")])
                .collect(),
        }
    }

    /// A command that runs `line` in this shell; the caller sets the
    /// directory, pipes and environment.
    pub(crate) fn command(&self, line: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.args(self.args(line));
        command
    }

    /// Git Bash, which converts `/x`-looking arguments into Windows paths.
    pub(crate) fn is_git_bash(&self) -> bool {
        cfg!(windows) && self.kind == ShellKind::Bash
    }

    /// Windows PowerShell 5 (`powershell.exe`), which lacks `&&` and `||`.
    pub(crate) fn is_windows_powershell(&self) -> bool {
        self.kind == ShellKind::PowerShell
            && self
                .program
                .file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("powershell"))
    }
}

fn detect() -> Shell {
    #[cfg(windows)]
    {
        if let Some(program) = git_bash() {
            return Shell { program, kind: ShellKind::Bash };
        }
        let program = on_path("pwsh.exe")
            .or_else(|| on_path("powershell.exe"))
            .or_else(|| {
                let root = env::var_os("SystemRoot")?;
                let path = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
                path.is_file().then_some(path)
            })
            .unwrap_or_else(|| PathBuf::from("powershell.exe"));
        Shell { program, kind: ShellKind::PowerShell }
    }
    #[cfg(not(windows))]
    {
        let program = on_path("bash").unwrap_or_else(|| PathBuf::from("/bin/sh"));
        Shell { program, kind: ShellKind::Bash }
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).map(|dir| dir.join(name)).find(|candidate| candidate.is_file())
}

/// Git for Windows' `bin/bash.exe`: next to the `git.exe` on PATH (whose
/// parent, grandparent or great-grandparent is the install root, for the
/// `cmd/`, `bin/` and `mingw64/bin/` layouts), then the usual install roots.
#[cfg(windows)]
fn git_bash() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(git) = on_path("git.exe") {
        roots.extend(git.ancestors().skip(1).take(3).map(Path::to_path_buf));
    }
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(dir) = env::var_os(var) {
            roots.push(Path::new(&dir).join("Git"));
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        roots.push(Path::new(&local).join("Programs").join("Git"));
    }
    roots
        .into_iter()
        .map(|root| root.join("bin").join("bash.exe"))
        .find(|candidate| candidate.is_file() && !is_system32(candidate))
}

#[cfg(windows)]
fn is_system32(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case("system32") || part.as_os_str().eq_ignore_ascii_case("sysnative"))
}

/// What starting the shell costs before the command's first instruction.
/// Git Bash takes from a few hundred milliseconds to seconds; elsewhere it is
/// negligible and reported as zero.
static STARTUP: LazyLock<Duration> = LazyLock::new(|| measure_startup(shell()));

/// Starts measuring the startup cost in the background (once per process),
/// so the first command does not wait for it.
pub(crate) fn begin_measuring_startup() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = thread::Builder::new().name("dove-shell-startup".into()).spawn(|| {
            LazyLock::force(&STARTUP);
        });
    });
}

/// The measured startup cost (blocks while the measurement is running).
pub(crate) fn startup_cost() -> Duration {
    *STARTUP
}

fn measure_startup(shell: &Shell) -> Duration {
    if !shell.is_git_bash() {
        return Duration::ZERO;
    }
    // The fastest of two runs: the first one may pay for a cold disk cache.
    (0..2)
        .filter_map(|_| {
            let mut command = shell.command(":");
            command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            let started = Instant::now();
            let status = command.status().ok()?;
            status.success().then(|| started.elapsed())
        })
        .min()
        .map_or(Duration::ZERO, |cost| cost.min(Duration::from_secs(3)))
}
