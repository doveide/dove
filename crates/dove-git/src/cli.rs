//! Running the `git` (and `gh`) command line, for what libgit2 does not do
//! the way git does: applying patches to the index, rebasing and pushing.

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Output, Stdio},
};

use anyhow::{Context as _, Result, anyhow};

/// `program` with no console window on Windows, prompts off and output in
/// the C locale, so it can be parsed and never waits on a terminal.
pub(crate) fn command(program: &str, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if program == "git" {
        // Paths as they are, not octal-escaped.
        command.args(["-c", "core.quotepath=off"]);
    }
    dove_os::spawn::quiet(&mut command);
    command
}

fn finish(program: &str, args: &[&str], output: Output) -> Result<Vec<u8>> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or("failed")
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
        .take(6)
        .collect::<Vec<_>>()
        .join("\n");
    // The subcommand: past options, and the values of `-c` and `-C`.
    let mut words = args.iter().copied();
    let verb = loop {
        match words.next() {
            Some("-c" | "-C") => {
                words.next();
            }
            Some(arg) if arg.starts_with('-') => {}
            other => break other.unwrap_or(""),
        }
    };
    Err(anyhow!("{program} {verb}: {message}"))
}

/// Run `git args` in `root`, returning stdout.
pub(crate) fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command("git", root)
        .args(args)
        .output()
        .context("running git (is it installed and on PATH?)")?;
    finish("git", args, output)
}

/// Run `git args` in `root`, returning stdout as text.
pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String> {
    git_bytes(root, args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Run `git args` in `root` with `input` on stdin.
pub(crate) fn git_stdin(root: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let mut child = command("git", root)
        .args(args)
        .stdin(Stdio::piped())
        .spawn()
        .context("running git (is it installed and on PATH?)")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).context("writing to git")?;
    }
    let output = child.wait_with_output().context("waiting for git")?;
    finish("git", args, output).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Run `gh args` in `root`, returning stdout as text.
pub(crate) fn gh(root: &Path, args: &[&str]) -> Result<String> {
    let output = command("gh", root)
        .args(args)
        .output()
        .context("running gh (the GitHub CLI)")?;
    finish("gh", args, output).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The installed git's version as (major, minor), when it can be read.
pub(crate) fn git_version(root: &Path) -> Option<(u32, u32)> {
    let text = git(root, &["--version"]).ok()?;
    let version = text.split_whitespace().nth(2)?;
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??))
}
