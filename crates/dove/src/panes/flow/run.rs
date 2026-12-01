//! Running `git` and `gh` without a console window.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Result, anyhow};

fn command(program: &str, args: &[&str], cwd: Option<&Path>) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // `gh` asks nothing and prints no colour or pager when it sees these.
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "")
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// `program args…`'s stdout, or an error with its stderr when it failed.
pub fn output(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let out = command(program, args, cwd)
        .output()
        .map_err(|err| anyhow!("{program}: {err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = stderr.trim();
        return Err(anyhow!(
            "{program} {}: {}",
            args.first().copied().unwrap_or_default(),
            if message.is_empty() { "failed" } else { message }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Like [`output`], for commands that change something: stdout and stderr
/// together on success (gh prints URLs to either).
pub fn run_checked(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let out = command(program, args, cwd)
        .output()
        .map_err(|err| anyhow!("{program}: {err}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let message = stderr.trim();
        let message = if message.is_empty() { stdout.trim() } else { message };
        // The last line says what went wrong; earlier ones are progress.
        let message = message.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("failed");
        return Err(anyhow!("{message}"));
    }
    Ok(format!("{stdout}\n{stderr}"))
}

/// `git -C root args…` (no optional locks, so a refresh never blocks a commit).
pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let mut full = Vec::with_capacity(args.len() + 4);
    full.extend_from_slice(&["--no-optional-locks", "-c", "core.quotepath=false"]);
    full.extend_from_slice(args);
    output("git", &full, Some(root))
}

/// A git command that changes the repository.
pub fn git_checked(root: &Path, args: &[&str]) -> Result<String> {
    run_checked("git", args, Some(root))
}
