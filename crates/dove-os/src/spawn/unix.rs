use std::{
    ffi::OsString,
    io,
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

/// A child never opens a window of its own here.
pub(super) fn quiet(_command: &mut Command) {}

pub(super) fn own_group(command: &mut Command) {
    command.process_group(0);
    unblock_signals(command);
}

/// Out of dove's process group, so a Ctrl+C or hangup aimed at dove doesn't
/// reach it.
pub(super) fn detached(command: &mut Command) -> io::Result<Child> {
    own_group(command);
    command.spawn()
}

/// `command`'s child starts with no signal blocked, as in a terminal. It
/// inherits what the thread that starts it blocks, and the threads of macOS's
/// dispatch queues, where the app's background work runs, block nearly every
/// signal, as do the threads started from them: `kill`, `timeout` and Ctrl+C
/// would have no effect on the child or on anything it starts.
fn unblock_signals(command: &mut Command) {
    // Only where it is needed: with a `pre_exec`, std forks dove instead of
    // using the faster `posix_spawn`.
    if !blocks_signals() {
        return;
    }
    // SAFETY: between fork and exec only `sigemptyset` and `sigprocmask`,
    // which are async-signal-safe, on a set of the closure's own.
    unsafe {
        command.pre_exec(|| {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            if libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Whether this thread blocks any signal.
fn blocks_signals() -> bool {
    // SAFETY: no new set is given, so this only reads the mask into a set of
    // this function's own.
    unsafe {
        let mut blocked: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut blocked);
        libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut blocked);
        (1..32).any(|signal| libc::sigismember(&blocked, signal) == 1)
    }
}

pub(super) fn shell_line(line: &str) -> Command {
    let mut command = Command::new(shell_program());
    command.args(["-c", line]);
    command
}

pub(super) fn raw_arg(command: &mut Command, arg: &std::ffi::OsStr) {
    command.arg(arg);
}

pub(super) fn shell_program() -> PathBuf {
    Some(PathBuf::from("/bin/sh"))
        .filter(|path| path.is_file())
        .or_else(|| crate::paths::which("sh"))
        .unwrap_or_else(|| PathBuf::from("sh"))
}

pub(super) fn shell_line_parts(line: &str) -> super::ShellLine {
    super::ShellLine { program: shell_program(), args: vec!["-c".to_owned(), line.to_owned()], env: Vec::new() }
}

pub(super) fn start_apart(args: &[OsString], new_instance: bool) -> crate::Result<()> {
    // Resolved: a cask or package runs dove through a link on the PATH.
    let exe = std::env::current_exe()?.canonicalize()?;
    if cfg!(target_os = "macos")
        && let Some(bundle) = exe.ancestors().find(|path| path.extension().is_some_and(|ext| ext == "app"))
    {
        return open_bundle(bundle, new_instance, args);
    }
    Command::new(&exe).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    Ok(())
}

/// `open -a dove.app --args …`: the app starts as from the Dock (its own
/// process under launchd), with this terminal's `DOVE_*` variables
/// (`DOVE_HOME`). `-n` for a new instance; otherwise LaunchServices keeps to
/// one copy.
fn open_bundle(bundle: &Path, new_instance: bool, args: &[OsString]) -> crate::Result<()> {
    let mut open = Command::new("/usr/bin/open");
    if new_instance {
        open.arg("-n");
    }
    for (name, value) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| name.starts_with("DOVE_")) {
            let mut pair = name;
            pair.push("=");
            pair.push(value);
            open.arg("--env").arg(pair);
        }
    }
    let status = open.arg("-a").arg(bundle).arg("--args").args(args).status()?;
    if status.success() { Ok(()) } else { Err(crate::Error::Os(format!("open {status}"))) }
}
