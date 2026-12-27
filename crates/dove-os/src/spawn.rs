//! Starting processes the same way everywhere: no console window on Windows,
//! a process group of their own, detached daemons, and a shell line
//! (`cmd /d /s /c` or `sh -c`).
//!
//! Each takes the `std` [`Command`]; a `tokio::process::Command` passes its
//! `as_std_mut()`.

use std::{
    io,
    path::PathBuf,
    process::{Child, Command},
};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// No console window for `command`'s child: dove is a GUI program, and on
/// Windows every console program it starts would otherwise flash one up.
/// Elsewhere a child never opens a window of its own, so nothing changes.
pub fn quiet(command: &mut Command) -> &mut Command {
    imp::quiet(command);
    command
}

/// `command`'s child leads a process group of its own (Unix), so
/// [`crate::process::kill_tree`] on its pid reaches everything it starts and
/// a Ctrl+C aimed at dove's group doesn't. It starts with no signal blocked,
/// whatever the thread that calls this blocks, so call it on the thread that
/// spawns. On Windows `kill_tree` follows the processes' parents instead, and
/// nothing changes here.
pub fn own_group(command: &mut Command) -> &mut Command {
    imp::own_group(command);
    command
}

/// Start `command` as a daemon that outlives dove: out of dove's process
/// group (and, on Windows, out of dove's Job Object where the job allows it,
/// without a console), so closing dove's terminal or IDE doesn't end it. On
/// Windows it starts with the system's default error mode, not the quiet one
/// [`crate::process::silence_error_boxes`] gives dove: a program the user
/// runs in a terminal that can't start says so in Windows' own dialog, as in
/// any other terminal.
pub fn detached(command: &mut Command) -> io::Result<Child> {
    imp::detached(command)
}

/// Add `arg` to `command` as it is written: on Windows, where a program
/// gets one command line and parses it itself, without the quoting std
/// adds (for programs with their own rules: `msiexec`'s
/// `PROPERTY="value"`); elsewhere arguments are separate and it is a plain
/// one.
pub fn raw_arg(command: &mut Command, arg: impl AsRef<std::ffi::OsStr>) -> &mut Command {
    imp::raw_arg(command, arg.as_ref());
    command
}

/// Variables that make a child write UTF-8 into a pipe where it otherwise
/// wouldn't: Python on Windows writes the ANSI code page. Empty elsewhere.
pub const UTF8_PIPES: &[(&str, &str)] = if cfg!(windows) { &[("PYTHONIOENCODING", "utf-8"), ("PYTHONUTF8", "1")] } else { &[] };

/// The system shell running `line`: `cmd /D /S /C "line"` on Windows (the
/// line reaches cmd as written: `/S` drops only the outer quotes), `sh -c
/// line` elsewhere.
pub fn shell_line(line: &str) -> Command {
    imp::shell_line(line)
}

/// The system shell: `%ComSpec%` (`cmd.exe`) on Windows, `/bin/sh`
/// elsewhere (found on PATH when those are missing).
pub fn shell_program() -> PathBuf {
    imp::shell_program()
}

/// [`shell_line`] as plain data, for a command kept as a program and its
/// arguments until something else spawns it (a build step, a test run, a
/// language server): the child must get `env` too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellLine {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables the child needs on top of its environment. Windows: a line
    /// holding a `"` (or ending in `\`) can't pass through the argument
    /// quoting every spawner applies (cmd doesn't read `\"`), so it travels
    /// in a variable that `cmd /S /C %VARIABLE%` expands before parsing;
    /// its quotes, `&&` and pipes then work as typed, though a `%NAME%`
    /// in it is no longer expanded. Empty otherwise.
    pub env: Vec<(String, String)>,
}

/// The parts of [`shell_line`]`(line)`.
pub fn shell_line_parts(line: &str) -> ShellLine {
    imp::shell_line_parts(line)
}

/// Start dove's own binary apart from the terminal it was started from, with
/// `args`, and return once it has started: through LaunchServices (`open -a`)
/// when the binary is inside an app bundle (macOS), else in a process group
/// of its own with no terminal attached. `new_instance` asks LaunchServices
/// for a second copy. [`crate::Error::Unsupported`] on Windows, where a GUI
/// program never holds its terminal in the first place.
pub fn start_apart(args: &[std::ffi::OsString], new_instance: bool) -> crate::Result<()> {
    imp::start_apart(args, new_instance)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_shell_line_runs_as_written() {
        let line = if cfg!(windows) { r#"echo "a b"& echo c"# } else { r#"echo "a b"; echo c"# };
        let output = super::quiet(&mut super::shell_line(line)).output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
        assert_eq!(text, if cfg!(windows) { "\"a b\"\nc\n" } else { "a b\nc\n" });
    }

    /// Through std's argument quoting, with and without quotes in the line.
    #[test]
    fn shell_line_parts_run_as_written() {
        let run = |line: &str| {
            let parts = super::shell_line_parts(line);
            let mut command = std::process::Command::new(&parts.program);
            command.args(&parts.args).envs(parts.env.iter().map(|(name, value)| (name, value)));
            let output = super::quiet(&mut command).output().unwrap();
            assert!(output.status.success(), "{line}: {output:?}");
            String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
        };
        let joined = if cfg!(windows) { "echo a b& echo c" } else { "echo a b; echo c" };
        assert_eq!(run(joined), "a b\nc\n");
        let quoted = r#"echo "a  b" && echo second"#;
        assert_eq!(run(quoted), if cfg!(windows) { "\"a  b\" \nsecond\n" } else { "a  b\nsecond\n" });
    }

    /// Both put the child in a process group of its own, out of reach of a
    /// Ctrl+C or hangup aimed at this one.
    #[cfg(unix)]
    #[test]
    fn detached_and_own_group_children_lead_their_own_group() {
        let sleep = || {
            let mut command = std::process::Command::new("sleep");
            command.arg("60").stdin(std::process::Stdio::null());
            command
        };
        let detached = super::detached(&mut sleep()).unwrap();
        let grouped = super::own_group(&mut sleep()).spawn().unwrap();
        for mut child in [detached, grouped] {
            let pid = libc::pid_t::try_from(child.id()).unwrap();
            // SAFETY: plain queries.
            let (group, own) = unsafe { (libc::getpgid(pid), libc::getpgid(0)) };
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(group, pid);
            assert_ne!(group, own);
        }
    }

    /// The app starts programs from threads that block nearly every signal
    /// (macOS's dispatch queues); the programs still take them.
    #[cfg(unix)]
    #[test]
    fn a_child_takes_the_signals_its_starting_thread_blocks() {
        use std::os::unix::process::ExitStatusExt as _;
        let ended = std::thread::spawn(|| {
            // SAFETY: a set of this thread's own, and the mask of this thread only.
            unsafe {
                let mut all: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&mut all);
                assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &all, std::ptr::null_mut()), 0);
            }
            let line = || super::shell_line("kill -TERM $$; exit 3");
            let children = [
                super::own_group(&mut line()).spawn(),
                super::detached(&mut line()),
                crate::process::ProcessTree::prepare(&mut line()).spawn(),
            ];
            children.map(|child| child.unwrap().wait().unwrap().signal())
        });
        assert_eq!(ended.join().unwrap(), [Some(libc::SIGTERM); 3]);
    }
}
