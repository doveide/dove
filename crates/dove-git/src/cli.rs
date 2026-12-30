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
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "")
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

/// Query Git without optional locks so readers do not block writers.
pub fn git_read(root: &Path, args: &[&str]) -> Result<String> {
    let output =
        command("git", root).arg("--no-optional-locks").args(args).output().context("running git (is it installed and on PATH?)")?;
    finish("git", args, output).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Run a Git mutation, retaining both output streams on success.
pub fn git_checked(root: &Path, args: &[&str]) -> Result<String> {
    let output = command("git", root).args(args).output().context("running git (is it installed and on PATH?)")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(anyhow!("{}", failure(if stderr.trim().is_empty() { &stdout } else { &stderr })));
    }
    Ok(format!("{stdout}\n{stderr}"))
}

/// Preserve the refusal and filenames before Git's final "Aborting" line.
fn failure(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.rsplit('\r').find(|part| !part.trim().is_empty()).unwrap_or_default().trim_end())
        .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
        .collect();
    if lines.is_empty() {
        return "failed".into();
    }
    if text.contains("would be overwritten") { lines.join("\n") } else { lines[lines.len().saturating_sub(8)..].join("\n") }
}

/// Return an actual no-index patch, distinguishing different files from a
/// Git error (which may also exit 1).
pub fn diff_no_index(root: &Path, old: &Path, new: &Path) -> Result<String> {
    for operand in [old, new] {
        let metadata = std::fs::metadata(operand).with_context(|| format!("reading diff operand {}", operand.display()))?;
        if !metadata.is_file() {
            return Err(anyhow!("diff operand {} is not a file", operand.display()));
        }
        std::fs::File::open(operand).with_context(|| format!("opening diff operand {}", operand.display()))?;
    }
    let output = command("git", root)
        // Neutralize CRLF conversion warnings (Windows defaults to autocrlf=true)
        // so clean diffs don't emit stderr noise and fail the empty-stderr check.
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false", "diff", "--no-index", "--no-color", "-U4", "--"])
        .arg(old)
        .arg(new)
        .output()
        .context("running git diff --no-index (is it installed and on PATH?)")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let patch = String::from_utf8_lossy(&output.stdout).into_owned();
    if !stderr.trim().is_empty()
        || !(output.status.success() && patch.is_empty()
            || output.status.code() == Some(1) && patch.starts_with("diff --git ") && patch.contains("\n@@"))
    {
        let status = output.status.code().map_or_else(|| output.status.to_string(), |code| format!("exit {code}"));
        let reason = match (stderr.trim(), patch.trim()) {
            ("", "") => "failed".to_owned(),
            ("", stdout) => stdout.to_owned(),
            (stderr, "") => stderr.to_owned(),
            (stderr, stdout) => format!("{stderr}\n{stdout}"),
        };
        return Err(anyhow!("git diff --no-index: {status}: {reason}"));
    }
    Ok(patch)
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

    #[test]
    fn read_and_checked_return_success_output_and_preserve_spawn_cause() {
        let root = std::env::temp_dir();
        assert!(git_read(&root, &["--version"]).unwrap().starts_with("git version"));
        assert!(git_checked(&root, &["--version"]).unwrap().contains("git version"));
        let missing = root.join(format!("dove-no-git-cwd-{}-{}", std::process::id(), "not-present"));
        let error = format!("{:#}", git_read(&missing, &["--version"]).unwrap_err());
        assert!(error.contains("No such file") || error.contains("not found"), "{error}");
        let error = format!("{:#}", git_checked(&missing, &["--version"]).unwrap_err());
        assert!(error.contains("No such file") || error.contains("not found"), "{error}");
    }

    #[test]
    fn read_needs_no_index_lock_and_keeps_unicode_path() {
        let root = std::env::temp_dir().join(format!(
            "dove-read-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let repo = git2::Repository::init(&root).unwrap();
        std::fs::write(root.join("café.txt"), "untracked\n").unwrap();
        std::fs::write(repo.path().join("index.lock"), "writer").unwrap();
        assert_eq!(git_read(&root, &["status", "--porcelain"]).unwrap(), "?? café.txt\n");
        assert_eq!(std::fs::read_to_string(repo.path().join("index.lock")).unwrap(), "writer");
        drop(repo);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn checked_success_keeps_both_streams_and_failure_has_reason() {
        let root = std::env::temp_dir();
        let success = git_checked(&root, &["-c", "alias.both=!printf result; printf diagnostic >&2", "both"]).unwrap();
        assert_eq!(success, "result\ndiagnostic");
        let error =
            git_checked(&root, &["-c", "alias.refused=!printf 'reason\\nAborting\\n' >&2; exit 1", "refused"]).unwrap_err().to_string();
        assert!(error.contains("reason") && error.contains("Aborting"), "{error}");
    }

    #[test]
    fn no_index_equal_different_and_missing_operand() {
        let dir = std::env::temp_dir().join(format!(
            "dove-no-index-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, "before\n").unwrap();
        std::fs::write(&b, "before\n").unwrap();
        assert_eq!(diff_no_index(&dir, &a, &b).unwrap(), "");
        std::fs::write(&b, "after\n").unwrap();
        let patch = diff_no_index(&dir, &a, &b).unwrap();
        assert!(patch.starts_with("diff --git "), "{patch}");
        assert!(patch.contains("-before") && patch.contains("+after"), "{patch}");
        std::fs::remove_file(&b).unwrap();
        let error = format!("{:#}", diff_no_index(&dir, &a, &b).unwrap_err());
        assert!(error.contains("b.txt"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_index_ignores_autocrlf_warnings_on_lf_files() {
        let dir = std::env::temp_dir().join(format!(
            "dove-no-index-crlf-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        git_checked(&dir, &["init", "-q"]).unwrap();
        git_checked(&dir, &["config", "core.autocrlf", "true"]).unwrap();
        git_checked(&dir, &["config", "core.safecrlf", "warn"]).unwrap();
        let (a, b) = (dir.join("a.json"), dir.join("b.json"));
        std::fs::write(&a, "same\n").unwrap();
        std::fs::write(&b, "same\n").unwrap();
        assert_eq!(diff_no_index(&dir, &a, &b).unwrap(), "");
        std::fs::write(&b, "changed\n").unwrap();
        let patch = diff_no_index(&dir, &a, &b).unwrap();
        assert!(patch.starts_with("diff --git ") && patch.contains("-same") && patch.contains("+changed"), "{patch}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_index_git_failure_keeps_exit_status_and_stderr() {
        let dir = std::env::temp_dir().join(format!(
            "dove-bad-diff-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        git_checked(&dir, &["init", "-q"]).unwrap();
        let (a, b) = (dir.join("old.json"), dir.join("new.json"));
        std::fs::write(&a, "old\n").unwrap();
        std::fs::write(&b, "new\n").unwrap();
        std::fs::write(dir.join(".git/config"), "[core\n").unwrap();
        let error = format!("{:#}", diff_no_index(&dir, &a, &b).unwrap_err());
        assert!(error.contains("exit 128"), "{error}");
        assert!(error.contains("bad config line"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_switch_refusal_preserves_overwritten_file_reason() {
        let mut reason = String::from("error: Your local changes to the following files would be overwritten by checkout:\n");
        for i in 0..24 {
            reason.push_str(&format!("\tsrc/file-{i}.rs\n"));
        }
        reason.push_str("Please commit your changes or stash them before you switch branches.\nAborting\n");
        let error = failure(&reason);
        assert!(error.contains("would be overwritten"), "{error}");
        assert!(error.contains("src/file-0.rs"), "{error}");
        assert!(error.contains("Aborting"), "{error}");
    }

    #[test]
    fn no_index_spawn_error_preserves_os_cause() {
        let root = std::env::temp_dir();
        let dir = root.join(format!(
            "dove-spawn-diff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "old").unwrap();
        std::fs::write(&b, "new").unwrap();
        let missing = dir.join("nonexistent-cwd");
        let error = format!("{:#}", diff_no_index(&missing, &a, &b).unwrap_err());
        assert!(error.contains("No such file") || error.contains("not found"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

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
