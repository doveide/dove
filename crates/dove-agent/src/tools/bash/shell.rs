//! The shell commands run in, chosen once per process.
//!
//! bash where there is one (models write bash far more reliably than
//! PowerShell): on Windows Git for Windows' (`dove_os::shells::bash`), else
//! PowerShell.

use std::{
    path::{Path, PathBuf},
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

/// Conservative maximum command-line length (in bytes, counting `"` and `\`
/// twice because Windows `CreateProcessW` escapes them) passed inline to
/// `-c` / `-Command`.
///
/// MSYS2 (`msys-2.0.dll`, used by Git Bash on Windows) silently truncates any
/// single quoted command-line argument at 8,186 bytes — leaving a long
/// heredoc to print an EOF warning and exit 0 with a half-written file.
/// Windows `CreateProcessW` fails outright at 32,767 UTF-16 code units, and
/// Linux `MAX_ARG_STRLEN` fails with `E2BIG` at 128 KiB. Running longer lines
/// from a temporary script file avoids all of those limits on every platform
/// while keeping ordinary short commands zero-overhead.
pub(crate) const INLINE_LIMIT: usize = 4 * 1024;

/// A temporary script file holding a command line too long to pass inline as
/// a shell argument. Deleted when dropped (after the process finishes, or
/// when an adopted/started service owning it ends).
#[derive(Debug)]
pub(crate) struct ScriptFile {
    path: PathBuf,
}

impl ScriptFile {
    fn write(dir: Option<&Path>, extension: &str, bytes: &[u8]) -> std::io::Result<Self> {
        let write_in = |folder: &Path| -> std::io::Result<Self> {
            std::fs::create_dir_all(folder)?;
            let path = folder.join(format!("dove-cmd-{}.{extension}", uuid::Uuid::now_v7()));
            std::fs::write(&path, bytes)?;
            Ok(Self { path })
        };
        let fallback = || std::env::temp_dir().join("dove-scripts");
        match dir {
            Some(dir) => write_in(dir).or_else(|_| write_in(&fallback())),
            None => write_in(&fallback()),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScriptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A prepared [`Command`] together with any temporary [`ScriptFile`] that must
/// stay on disk while the shell reads it.
pub(crate) struct PreparedCommand {
    pub command: Command,
    pub script: Option<ScriptFile>,
}

static SHELL: LazyLock<Shell> = LazyLock::new(detect);

/// The shell for this process (detected on first use).
pub fn shell() -> &'static Shell {
    &SHELL
}

impl Shell {
    /// Whether `line` is too long to pass inline as a single shell argument.
    pub(crate) fn needs_script(&self, line: &str) -> bool {
        let prefix = match self.kind {
            ShellKind::Bash => 0,
            ShellKind::PowerShell => POWERSHELL_UTF8.len(),
        };
        let escaped = prefix + line.len() + line.bytes().filter(|&b| matches!(b, b'"' | b'\\')).count();
        escaped > INLINE_LIMIT
    }

    /// The arguments that run `line` inline.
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

    /// Writes `line` to a temporary script file in `script_dir` (falling back
    /// to the system temp folder) and returns the arguments that execute it.
    pub(crate) fn script_args_for(&self, line: &str, script_dir: Option<&Path>) -> Option<(Vec<String>, ScriptFile)> {
        let (ext, bytes) = self.script_contents(line);
        match ScriptFile::write(script_dir, ext, &bytes) {
            Ok(script) => {
                let path = script.path().to_string_lossy().into_owned();
                let args = match self.kind {
                    ShellKind::Bash => vec!["--".to_owned(), path],
                    ShellKind::PowerShell => {
                        let mut args: Vec<String> = ["-NoLogo", "-NoProfile", "-NonInteractive"].into_iter().map(str::to_owned).collect();
                        if cfg!(windows) {
                            args.extend(["-ExecutionPolicy".to_owned(), "Bypass".to_owned()]);
                        }
                        args.extend(["-File".to_owned(), path]);
                        args
                    }
                };
                Some((args, script))
            }
            Err(error) => {
                log::warn!("failed to write shell script file, falling back to inline command: {error}");
                None
            }
        }
    }

    /// A command that runs `line` inline; the caller sets the directory, pipes
    /// and environment.
    pub(crate) fn command(&self, line: &str) -> Command {
        let mut command = Command::new(&self.program);
        command.args(self.args(line));
        command
    }

    /// A command that runs `line`, writing it to a temporary script file in
    /// `script_dir` when it exceeds [`INLINE_LIMIT`].
    pub(crate) fn prepared_command(&self, line: &str, script_dir: Option<&Path>) -> PreparedCommand {
        if !self.needs_script(line) {
            return PreparedCommand { command: self.command(line), script: None };
        }
        let (ext, bytes) = self.script_contents(line);
        match ScriptFile::write(script_dir, ext, &bytes) {
            Ok(script) => {
                let mut command = Command::new(&self.program);
                match self.kind {
                    ShellKind::Bash => {
                        command.arg("--").arg(script.path());
                    }
                    ShellKind::PowerShell => {
                        command.args(["-NoLogo", "-NoProfile", "-NonInteractive"]);
                        if cfg!(windows) {
                            command.args(["-ExecutionPolicy", "Bypass"]);
                        }
                        command.arg("-File").arg(script.path());
                    }
                }
                PreparedCommand { command, script: Some(script) }
            }
            Err(error) => {
                log::warn!("failed to write shell script file, falling back to inline command: {error}");
                PreparedCommand { command: self.command(line), script: None }
            }
        }
    }

    fn script_contents(&self, line: &str) -> (&'static str, Vec<u8>) {
        match self.kind {
            ShellKind::Bash => ("sh", line.as_bytes().to_vec()),
            ShellKind::PowerShell => {
                // UTF-8 BOM so Windows PowerShell 5 decodes non-ASCII text as
                // UTF-8, UTF-8 output encoding preamble matching inline
                // `-Command`, and a trailing `$?` check so failing cmdlets and
                // native commands exit 1 instead of `-File`'s default exit 0.
                let mut bytes = Vec::with_capacity(3 + POWERSHELL_UTF8.len() + line.len() + 32);
                bytes.extend_from_slice(b"\xEF\xBB\xBF");
                bytes.extend_from_slice(POWERSHELL_UTF8.as_bytes());
                bytes.push(b'\n');
                bytes.extend_from_slice(line.as_bytes());
                bytes.extend_from_slice(b"\nif (-not $?) { exit 1 }\n");
                ("ps1", bytes)
            }
        }
    }

    /// Git Bash, which converts `/x`-looking arguments into Windows paths.
    pub(crate) fn is_git_bash(&self) -> bool {
        dove_os::shells::MSYS && self.kind == ShellKind::Bash
    }

    /// Windows PowerShell 5 (`powershell.exe`), which lacks `&&` and `||`.
    pub(crate) fn is_windows_powershell(&self) -> bool {
        self.kind == ShellKind::PowerShell && self.program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("powershell"))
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
