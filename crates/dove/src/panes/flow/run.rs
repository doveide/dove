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
    // Git's messages in English, as they are read here ("would be
    // overwritten"), whatever language the system is in.
    if Path::new(program).file_stem().is_some_and(|stem| stem == "git") {
        command.env("LC_ALL", "C");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_keeps_gits_reason_not_only_its_last_line() {
        let switch = "error: Your local changes to the following files would be overwritten by checkout:\n\tsrc/new_name.rs\nPlease commit your changes or stash them before you switch branches.\nAborting\n";
        let message = failure(switch);
        assert_eq!(message, switch.trim_end());
        assert!(crate::shell::branches::is_blocked_by_changes(&message));

        let fetch = "Receiving objects:  10%\rReceiving objects: 100%\nhint: try again\n\nfatal: could not read from remote\n";
        assert_eq!(failure(fetch), "Receiving objects: 100%\nfatal: could not read from remote");

        let long: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        assert_eq!(failure(&long).lines().collect::<Vec<_>>(), (13..=20).map(|n| format!("line {n}")).collect::<Vec<_>>());
        assert_eq!(failure(" \n"), "failed");
    }

    #[test]
    fn git_answers_in_english_whatever_the_systems_language() {
        let locale = |program: &str| {
            command(program, &[], None)
                .get_envs()
                .find(|(key, _)| *key == "LC_ALL")
                .and_then(|(_, value)| value.map(|value| value.to_owned()))
        };
        assert_eq!(locale("git").as_deref(), Some(std::ffi::OsStr::new("C")));
        assert_eq!(locale("/usr/bin/git").as_deref(), Some(std::ffi::OsStr::new("C")));
        assert_eq!(locale("gh"), None);
    }
}
