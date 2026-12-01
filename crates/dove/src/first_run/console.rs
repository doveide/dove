//! Run a command in a console window of its own and wait for it to close:
//! the Languages step's installs (winget and npm show their progress
//! there). dove has no console to share, so `start` gives the program one.

use std::path::Path;

/// Whether [`run`] can open a console here.
pub fn available() -> bool {
    cfg!(windows)
}

/// Run `program args` in a console titled `title` and wait until it exits.
/// `Ok(true)` when it exited with status 0. With `pause_on_error` a failing
/// command keeps its window open until a key is pressed, so its error can
/// be read. Blocking: call it off the UI thread.
#[cfg(windows)]
pub fn run(title: &str, program: &Path, args: &[String], pause_on_error: bool) -> Result<bool, String> {
    use std::os::windows::process::CommandExt as _;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // The program is always quoted: with `cmd /S` the quotes pair up, so
    // `||` and `&` below stay inside the outer cmd's quotes and reach the
    // inner one.
    let mut line = vec![format!("\"{}\"", program.to_string_lossy())];
    line.extend(args.iter().map(|arg| quote(arg)));
    let mut line = line.join(" ");
    if pause_on_error {
        line.push_str(" || (pause & exit /b 1)");
    }
    let title = title.replace('"', "'");
    let status = std::process::Command::new("cmd.exe")
        .args(["/D", "/S", "/C"])
        .raw_arg(format!("\"start \"{title}\" /WAIT cmd.exe /D /S /C \"{line}\"\""))
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|err| format!("couldn't open a console: {err}"))?;
    Ok(status.success())
}

#[cfg(not(windows))]
pub fn run(_title: &str, _program: &Path, _args: &[String], _pause_on_error: bool) -> Result<bool, String> {
    Err("opening a console isn't supported on this platform".to_string())
}

#[cfg(windows)]
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"', '&', '|', '<', '>', '^']) {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\\\""))
}
