use std::{
    io,
    os::windows::process::CommandExt as _,
    path::PathBuf,
    process::{Child, Command},
};

use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_DEFAULT_ERROR_MODE, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS,
};

pub(super) fn quiet(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

/// `kill_tree` walks the processes' parents (`taskkill /T`): no group needed.
pub(super) fn own_group(_command: &mut Command) {}

pub(super) fn detached(command: &mut Command) -> io::Result<Child> {
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_DEFAULT_ERROR_MODE;
    // Leaving dove's job (a terminal's or an IDE's) lets the daemon outlive
    // it; jobs that forbid breakaway fail the spawn, so retry inside.
    match command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn() {
        Ok(child) => Ok(child),
        Err(_) => command.creation_flags(flags).spawn(),
    }
}

pub(super) fn shell_line(line: &str) -> Command {
    let mut command = Command::new(shell_program());
    command.args(["/D", "/S", "/C"]).raw_arg(format!("\"{line}\""));
    command
}

pub(super) fn raw_arg(command: &mut Command, arg: &std::ffi::OsStr) {
    command.raw_arg(arg);
}

pub(super) fn shell_program() -> PathBuf {
    std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| crate::paths::which("cmd"))
        .unwrap_or_else(|| PathBuf::from("cmd.exe"))
}

/// The variable a line that can't be an argument reaches cmd in.
const LINE_VARIABLE: &str = "DOVE_SHELL_LINE";

pub(super) fn shell_line_parts(line: &str) -> super::ShellLine {
    let mut args: Vec<String> = ["/D", "/S", "/C"].map(str::to_owned).into();
    let mut env = Vec::new();
    // Quoted whole (when it has a space) or not at all, the line reaches cmd
    // as written; a `"` or a final `\` would come through escaped.
    if line.contains('"') || line.ends_with('\\') {
        args.push(format!("%{LINE_VARIABLE}%"));
        env.push((LINE_VARIABLE.to_owned(), line.to_owned()));
    } else {
        args.push(line.to_owned());
    }
    super::ShellLine { program: shell_program(), args, env }
}

pub(super) fn start_apart(_args: &[std::ffi::OsString], _new_instance: bool) -> crate::Result<()> {
    Err(crate::Error::Unsupported("a Windows GUI program never holds the terminal it was started from"))
}
