//! The `dove` command, as `code` and `zed` work in a terminal: `dove [FOLDER]`
//! hands the folder to the running dove (`projects::instance`), or starts dove
//! apart from the terminal and returns, so closing the terminal or pressing
//! Ctrl+C there doesn't take dove with it.
//!
//! The command is dove's own binary, so it can't drift from the app:
//! - macOS: the Homebrew cask links it onto the PATH
//!   (`tools/release/homebrew-cask.sh`); a `.dmg` install links
//!   `/usr/local/bin/dove` from the dove menu ([`install_command`]). It
//!   starts the app through LaunchServices (`open -a`), as the Dock does.
//! - Linux: the binary detaches itself into its own process group.
//! - Windows: release builds are GUI programs, which shells don't wait for
//!   and which start with nowhere to print ([`attach_console`]).

use std::path::Path;

use crate::projects::instance::Args;

/// Start dove apart from this terminal and say whether it did; the caller
/// then exits. Only for a release build started from a terminal (stdin is a
/// tty) without `--foreground`: Finder, the Dock, scripts and `cargo run` run
/// in place. A start that fails says so and runs here.
pub fn detach(args: &Args, cwd: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::io::IsTerminal as _;
        if cfg!(debug_assertions) || args.foreground || !std::io::stdin().is_terminal() {
            return false;
        }
        let forwarded = crate::projects::instance::relaunch_args(args, cwd);
        match unix::start(args.new_instance, &forwarded) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("dove: couldn't start apart from this terminal ({err}); running here");
                false
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (args, cwd);
        false
    }
}

/// Point what dove prints before it exits (`--version`, `--help`, a folder
/// that is none) at the terminal it was started from. A Windows release
/// build is a GUI program: started from a prompt it has no standard output
/// or error, and its words would go nowhere. A stream that is redirected
/// (`dove --version > file`, a pipe) stays where it points. Only for a launch
/// that prints and ends: a dove that stayed attached would close with the
/// terminal.
pub fn attach_console() {
    #[cfg(windows)]
    win::attach_console();
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;

    // Declared here rather than through the `windows` crate: its
    // `Win32_System_Console` feature would rebuild `windows` and everything on it.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process: u32) -> i32;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
    }

    pub fn attach_console() {
        // Null without a console, INVALID_HANDLE_VALUE on an error.
        let absent = |handle: *mut c_void| handle.is_null() || handle as isize == -1;
        // SAFETY: the three take and return plain values, and a handle put
        // back is one this process already held.
        unsafe {
            let (out, err) = (GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE));
            if (absent(out) || absent(err)) && AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
                // Attaching points every standard handle at the console: a
                // redirected one goes back.
                if !absent(out) {
                    SetStdHandle(STD_OUTPUT_HANDLE, out);
                }
                if !absent(err) {
                    SetStdHandle(STD_ERROR_HANDLE, err);
                }
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::{
        ffi::OsString,
        io,
        os::unix::process::CommandExt as _,
        path::Path,
        process::{Command, Stdio},
    };

    /// Start dove with `forwarded`: through LaunchServices when this binary
    /// is inside an app bundle (macOS), else this binary in a process group
    /// of its own with no terminal attached.
    pub fn start(new_instance: bool, forwarded: &[OsString]) -> io::Result<()> {
        // Resolved: the cask runs dove through a link on the PATH.
        let exe = std::env::current_exe()?.canonicalize()?;
        if cfg!(target_os = "macos")
            && let Some(bundle) = exe.ancestors().find(|path| path.extension().is_some_and(|ext| ext == "app"))
        {
            return open_bundle(bundle, new_instance, forwarded);
        }
        Command::new(&exe)
            .args(forwarded)
            .arg("--foreground")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(drop)
    }

    /// `open -a dove.app --args …`: the app starts as from the Dock (its own
    /// process under launchd, the login shell's environment adopted in
    /// `shell_env`), with this terminal's `DOVE_*` variables (`DOVE_HOME`).
    /// `-n` for `--new-instance`; otherwise LaunchServices keeps to one dove.
    fn open_bundle(bundle: &Path, new_instance: bool, forwarded: &[OsString]) -> io::Result<()> {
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
        let status = open.arg("-a").arg(bundle).arg("--args").args(forwarded).status()?;
        if status.success() { Ok(()) } else { Err(io::Error::other(format!("open {status}"))) }
    }
}

/// Where [`install_command`] links the `dove` command: on the PATH macOS
/// sets up (`/etc/paths`), as VS Code and Zed do.
#[cfg(target_os = "macos")]
pub const COMMAND_LINK: &str = "/usr/local/bin/dove";

/// Link [`COMMAND_LINK`] to this dove, replacing an earlier link (never a
/// file of another program). macOS asks for an administrator's password
/// when `/usr/local/bin` isn't the user's to write; `Ok(false)` when that
/// prompt was cancelled.
#[cfg(target_os = "macos")]
pub fn install_command() -> anyhow::Result<bool> {
    use std::{io, process::Command};

    let exe = std::env::current_exe()?.canonicalize()?;
    let link = Path::new(COMMAND_LINK);
    let dir = link.parent().unwrap_or(Path::new("/"));
    if link.symlink_metadata().is_ok_and(|meta| !meta.file_type().is_symlink()) {
        anyhow::bail!("{COMMAND_LINK} is another program's; remove it, then try again");
    }
    let direct = (|| {
        std::fs::create_dir_all(dir)?;
        match std::fs::remove_file(link) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        std::os::unix::fs::symlink(&exe, link)
    })();
    match direct {
        Ok(()) => return Ok(true),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
        Err(err) => return Err(err.into()),
    }
    let script = format!("{} with administrator privileges", link_script(dir, &exe, link));
    let output = Command::new("/usr/bin/osascript").arg("-e").arg(script).output()?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // -128: the password prompt was cancelled.
    if stderr.contains("(-128)") {
        return Ok(false);
    }
    match stderr.trim() {
        "" => anyhow::bail!("osascript {}", output.status),
        message => anyhow::bail!("{message}"),
    }
}

/// The AppleScript that makes `dir` and links `link` to `exe` in a shell.
#[cfg(target_os = "macos")]
fn link_script(dir: &Path, exe: &Path, link: &Path) -> String {
    format!(
        "do shell script \"mkdir -p \" & quoted form of \"{}\" & \" && ln -sf \" & quoted form of \"{}\" & \" \" & quoted form of \"{}\"",
        applescript_text(&dir.to_string_lossy()),
        applescript_text(&exe.to_string_lossy()),
        applescript_text(&link.to_string_lossy()),
    )
}

/// `text` inside an AppleScript string literal.
#[cfg(target_os = "macos")]
fn applescript_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The admin fallback's script, run without the password prompt: paths
    /// with spaces, quotes and backslashes reach the shell intact.
    #[test]
    fn the_link_script_quotes_awkward_paths() {
        let root = std::env::temp_dir().join(format!("dove-cli-{}", std::process::id()));
        let dir = root.join(r#"it's a "bin" \ dir"#);
        let exe = root.join(r#"dove's "app" \ exe"#);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&exe, "").unwrap();
        let link = dir.join("dove");
        let output = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(link_script(&dir, &exe, &link))
            .output()
            .unwrap();
        let target = std::fs::read_link(&link);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(target.unwrap(), exe);
    }
}
