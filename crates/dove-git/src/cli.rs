//! Running the `git` (and `gh`) command line, for what libgit2 does not do
//! the way git does: applying patches to the index, rebasing and pushing.

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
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
    Err(anyhow!("{program} {}: {message}", verb(args)))
}

/// The subcommand: past options, and the values of `-c` and `-C`.
fn verb<'a>(args: &[&'a str]) -> &'a str {
    let mut words = args.iter().copied();
    loop {
        match words.next() {
            Some("-c" | "-C") => {
                words.next();
            }
            Some(arg) if arg.starts_with('-') => {}
            other => break other.unwrap_or(""),
        }
    }
}

/// Run `git args` in `root`, returning stdout.
pub(crate) fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = command("git", root).args(args).output().context("running git (is it installed and on PATH?)")?;
    finish("git", args, output)
}

/// Run `git args` in `root`, returning stdout as text.
pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String> {
    git_bytes(root, args).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// How long a git command that talks to a remote (fetch, pull, push) may
/// run: past it the connection stalled, or a sign-in waits for an answer
/// nobody gives.
pub(crate) const NETWORK_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Run `git args` in `root` as [`git`] does, for at most `limit`: past it
/// git and everything it started (ssh, a credential helper) is stopped and
/// this fails.
pub(crate) fn git_within(root: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let mut command = command("git", root);
    command.args(args);
    dove_os::spawn::own_group(&mut command);
    let child = command.spawn().context("running git (is it installed and on PATH?)")?;
    let pid = child.id();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    match receiver.recv_timeout(limit) {
        Ok(output) => finish("git", args, output.context("waiting for git")?).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        Err(_) => {
            dove_os::process::kill_tree(pid);
            let minutes = limit.as_secs().div_ceil(60).max(1);
            Err(anyhow!(
                "git {}: stopped after {minutes} minute{} without an answer from the remote. Check the connection, or a sign-in window waiting for you, then try again.",
                verb(args),
                if minutes == 1 { "" } else { "s" }
            ))
        }
    }
}

/// Run `git args` in `root` with `input` on stdin.
///
/// Writes `input` on a scoped thread while draining stdout and stderr so large
/// payloads cannot deadlock when git writes output before EOF on stdin.
pub(crate) fn git_stdin(root: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    let mut child = command("git", root).args(args).stdin(Stdio::piped()).spawn().context("running git (is it installed and on PATH?)")?;
    let stdin = child.stdin.take();
    let (write_result, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            if let Some(mut stdin) = stdin {
                stdin.write_all(input)?;
            }
            Ok(())
        });
        let output = child.wait_with_output();
        let write_result = writer.join().unwrap_or_else(|_| Err(std::io::Error::other("stdin writer thread panicked")));
        (write_result, output)
    });
    let output = output.context("waiting for git")?;
    // Prefer git's own error message when the child rejected the input early
    // (closing stdin with EPIPE) over a generic broken-pipe write error.
    let result = finish("git", args, output).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    match result {
        Ok(stdout) => {
            write_result.context("writing to git")?;
            Ok(stdout)
        }
        Err(err) => Err(err),
    }
}

/// Run `gh args` in `root`, returning stdout as text.
pub(crate) fn gh(root: &Path, args: &[&str]) -> Result<String> {
    let output = command("gh", root).args(args).output().context("running gh (the GitHub CLI)")?;
    finish("gh", args, output).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The installed git's version as (major, minor), when it can be read.
pub(crate) fn git_version(root: &Path) -> Option<(u32, u32)> {
    let text = git(root, &["--version"]).ok()?;
    let version = text.split_whitespace().nth(2)?;
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??))
}

// The hanging git is a shell alias (`!sleep`), so the test runs on Unix.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A git that never answers is stopped at its limit, with what it
    /// started.
    #[test]
    fn a_git_command_that_hangs_is_stopped_at_its_limit() {
        let root = std::env::temp_dir();
        let started = std::time::Instant::now();
        let error = git_within(&root, &["-c", "alias.hang=!sleep 30", "hang"], Duration::from_millis(300)).unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(10), "it waited {:?}", started.elapsed());
        assert!(error.starts_with("git hang: stopped after 1 minute"), "{error}");
        assert_eq!(git_within(&root, &["--version"], Duration::from_secs(30)).unwrap().split_whitespace().next(), Some("git"));
    }
}

#[cfg(test)]
mod stdin_tests {
    use super::*;

    #[test]
    fn git_stdin_handles_large_payloads_without_deadlocking() {
        let root = std::env::temp_dir().join(format!("dove-git-stdin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(root.join("a.txt"), "hello\n").unwrap();
        git(&root, &["add", "a.txt"]).unwrap();
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"]).unwrap();
        let head = git(&root, &["rev-parse", "HEAD"]).unwrap();
        // Repeat HEAD enough times (> 128 KiB) to exceed OS pipe buffers while git writes stdout.
        let payload = head.repeat(4000);
        assert!(payload.len() > 128 * 1024);
        let out = git_stdin(&root, &["cat-file", "--batch-check"], payload.as_bytes()).unwrap();
        assert_eq!(out.lines().count(), 4000);
        let _ = std::fs::remove_dir_all(&root);
    }
}
