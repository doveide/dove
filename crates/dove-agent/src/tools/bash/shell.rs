//! The shell commands run in, chosen once per process.
//!
//! bash where there is one (models write bash far more reliably than
//! PowerShell): on Windows Git for Windows' (`dove_os::shells::bash`), else
//! PowerShell.

use std::{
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
        dove_os::shells::MSYS && self.kind == ShellKind::Bash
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
    if let Some(program) = dove_os::shells::bash() {
        return Shell { program, kind: ShellKind::Bash };
    }
    let program = dove_os::shells::powershell().unwrap_or_else(|| PathBuf::from("powershell.exe"));
    Shell { program, kind: ShellKind::PowerShell }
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
            dove_os::spawn::quiet(&mut command);
            let started = Instant::now();
            let status = command.status().ok()?;
            status.success().then(|| started.elapsed())
        })
        .min()
        .map_or(Duration::ZERO, |cost| cost.min(Duration::from_secs(3)))
}
