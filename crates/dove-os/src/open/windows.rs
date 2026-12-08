use std::{os::windows::process::CommandExt as _, path::Path, process::Command};

use super::PackageManager;
use crate::{Error, Result};

pub(super) const PACKAGE_MANAGERS: &[PackageManager] = &[PackageManager::Winget];

/// `program args` as one cmd line: the program always quoted (with `cmd /S`
/// the quotes pair up, so `||` and `&` after it stay inside the outer cmd's
/// quotes and reach the inner one), an argument when it needs to be.
fn line(program: &Path, args: &[String]) -> String {
    fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '"', '&', '|', '<', '>', '^']) {
            return arg.to_owned();
        }
        format!("\"{}\"", arg.replace('"', "\\\""))
    }
    let mut line = vec![format!("\"{}\"", program.to_string_lossy())];
    line.extend(args.iter().map(|arg| quote(arg)));
    format!("{} || (pause & exit /b 1)", line.join(" "))
}

/// `start` a console of its own titled `title` running `program args`
/// (dove has no console to share); with `/WAIT`, wait until it closes.
fn start(title: &str, program: &Path, args: &[String], wait: bool) -> Result<bool> {
    let title = title.replace('"', "'");
    let wait = if wait { " /WAIT" } else { "" };
    let mut command = Command::new("cmd.exe");
    command.args(["/D", "/S", "/C"]).raw_arg(format!("\"start \"{title}\"{wait} cmd.exe /D /S /C \"{}\"\"", line(program, args)));
    crate::spawn::quiet(&mut command);
    let status = command.status().map_err(|error| Error::Os(format!("couldn't open a console: {error}")))?;
    Ok(status.success())
}

pub(super) fn start_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<()> {
    if start(title, program, args, false)? { Ok(()) } else { Err(Error::Os("couldn't open a console".into())) }
}

pub(super) fn run_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<bool> {
    start(title, program, args, true)
}
