//! Running `gh` without a console window.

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
    dove_os::spawn::quiet(&mut command);
    command
}

/// `program args…`'s stdout, or an error with its stderr when it failed.
pub fn output(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let out = command(program, args, cwd).output().map_err(|err| anyhow!("{program}: {err}"))?;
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
    let out = command(program, args, cwd).output().map_err(|err| anyhow!("{program}: {err}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let message = stderr.trim();
        return Err(anyhow!("{}", failure(if message.is_empty() { &stdout } else { &stderr })));
    }
    Ok(format!("{stdout}\n{stderr}"))
}

/// Lines of a failed command's message kept, at most.
const FAILURE_LINES: usize = 8;

/// What a failed command said, whole: git's reason comes before its last
/// line ("Your local changes to … would be overwritten …" before
/// "Aborting"). Progress redrawn with `\r` keeps only its last state, and
/// hints and blank lines go; a long message keeps its end.
fn failure(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.rsplit('\r').find(|part| !part.trim().is_empty()).unwrap_or_default().trim_end())
        .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
        .collect();
    if lines.is_empty() {
        return "failed".into();
    }
    lines[lines.len().saturating_sub(FAILURE_LINES)..].join("\n")
}
