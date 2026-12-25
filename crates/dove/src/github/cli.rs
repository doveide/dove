//! Quiet, noninteractive GitHub CLI execution shared by all surfaces.

use super::{GhError, parse};
use anyhow::{Result, anyhow};
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

/// Find gh without executing it, including installations made after Dove started.
pub fn program() -> Option<PathBuf> {
    dove_os::paths::find_program("gh")
        .or_else(|| dove_os::paths::which_in("gh", dove_os::paths::app_roots().into_iter().map(|root| root.join("GitHub CLI"))))
}

fn execute(program: Option<&Path>, args: &[&str], cwd: Option<&Path>, input: Option<&str>) -> Result<Output, GhError> {
    let program = program.ok_or(GhError::Missing)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("GH_PAGER", "")
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    dove_os::spawn::quiet(&mut command);
    let mut child = command.spawn().map_err(|err| {
        // A missing cwd also reports NotFound; only an absent executable
        // means that GitHub CLI needs installing.
        if err.kind() == std::io::ErrorKind::NotFound && !program.is_file() {
            GhError::Missing
        } else {
            GhError::Other(format!("gh: {err}"))
        }
    })?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(input.as_bytes()).map_err(|err| GhError::Other(format!("gh: {err}")))?;
    }
    child.wait_with_output().map_err(|err| GhError::Other(format!("gh: {err}")))
}

fn typed(out: Output) -> Result<String, GhError> {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() { Ok(stdout) } else { Err(parse::failure(&stdout, &String::from_utf8_lossy(&out.stderr))) }
}

/// Run gh with optional stdin, retaining typed API errors.
pub fn with_input(args: &[&str], cwd: &Path, input: Option<&str>) -> Result<String, GhError> {
    typed(execute(program().as_deref(), args, Some(cwd), input)?)
}

/// Raw exit status and both streams, including unsuccessful auth-status answers.
pub(super) fn raw(args: &[&str]) -> Result<Output, GhError> {
    raw_with(program().as_deref(), args)
}

pub(super) fn raw_with(program: Option<&Path>, args: &[&str]) -> Result<Output, GhError> {
    execute(program, args, None, None)
}

/// Read gh's stdout, or report its failure.
pub fn output(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    output_from(execute(program().as_deref(), args, cwd, None)?, args)
}

fn output_from(out: Output, args: &[&str]) -> Result<String> {
    if !out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = format!("{}\n{}", stdout.trim(), stderr.trim());
        return Err(anyhow!(
            "gh {}: {}",
            args.first().copied().unwrap_or_default(),
            if detail.trim().is_empty() { "failed" } else { detail.trim() }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn checked(out: Output) -> Result<String> {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let text = format!("{stdout}\n{stderr}");
        let lines: Vec<_> = text
            .lines()
            .map(|line| line.rsplit('\r').find(|part| !part.trim().is_empty()).unwrap_or_default().trim_end())
            .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
            .collect();
        return Err(anyhow!("{}", if lines.is_empty() { "failed".to_owned() } else { lines[lines.len().saturating_sub(8)..].join("\n") }));
    }
    Ok(format!("{stdout}\n{stderr}"))
}

/// Changing commands keep stdout and stderr (gh prints URLs to either).
pub fn run_checked(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    checked(execute(program().as_deref(), args, cwd, None)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Fixture {
        dir: PathBuf,
        executable: PathBuf,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture() -> Fixture {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("dove gh cli {} {}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("fixture.rs");
        let executable = dir.join(format!("local gh helper{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(
            &source,
            r##"
use std::io::{Read, Write};
fn main() {
    assert_eq!(std::env::var("GH_PROMPT_DISABLED").unwrap(), "1");
    assert_eq!(std::env::var("GH_NO_UPDATE_NOTIFIER").unwrap(), "1");
    assert_eq!(std::env::var("NO_COLOR").unwrap(), "1");
    assert_eq!(std::env::var("GH_PAGER").unwrap(), "");
    assert_eq!(std::env::var("GIT_TERMINAL_PROMPT").unwrap(), "0");
    match std::env::args().nth(1).as_deref().unwrap() {
        "stdin" => { let mut s = String::new(); std::io::stdin().read_to_string(&mut s).unwrap(); print!("{s}"); }
        "success" => { print!("https://example.test/pr/1"); eprint!("created"); }
        "signed-out" => { eprint!("not logged in: gh auth login"); std::process::exit(1); }
        "failure" => { print!("partial output"); eprint!("permission denied"); std::process::exit(1); }
        "stdout-failure" => { print!("cannot merge\nconflicting files\nhint: retry later\n"); std::process::exit(1); }
        "auth-valid-stdout" => {
            print!(r#"{{"hosts":{{"github.com":[{{"state":"error","active":false,"login":"broken"}},{{"state":"success","active":true,"login":"valid-user"}}]}}}}"#);
            eprint!("broken token");
            std::process::exit(1);
        }
        "auth-valid-stderr" => {
            print!("broken token");
            eprint!(r#"{{"hosts":{{"github.com":[{{"state":"success","active":true,"login":"valid-user"}},{{"state":"error","active":false,"login":"broken"}}]}}}}"#);
            std::process::exit(1);
        }
        "cwd" => print!("{}", std::env::current_dir().unwrap().display()),
        _ => std::process::exit(2),
    }
    std::io::stdout().flush().unwrap();
}
"##,
        )
        .unwrap();
        let result = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        Fixture { dir, executable }
    }

    #[test]
    fn missing_executable_is_missing_not_signed_out() {
        assert_eq!(execute(None, &[], None, None).unwrap_err(), GhError::Missing);
        let fixture = fixture();
        let missing = fixture.dir.join("does not exist");
        assert_eq!(execute(Some(&missing), &[], None, None).unwrap_err(), GhError::Missing);
    }

    #[test]
    fn missing_working_directory_does_not_mean_gh_is_missing() {
        let fixture = fixture();
        let missing = fixture.dir.join("missing working directory");
        assert!(matches!(execute(Some(&fixture.executable), &["success"], Some(&missing), None), Err(GhError::Other(_))));
    }

    #[test]
    fn spaced_executable_receives_exact_json_stdin_and_cwd() {
        let fixture = fixture();
        let json = "{\"query\":\"line\\nwith spaces\",\"variables\":{\"body\":\"α\"}}\n";
        let out = execute(Some(&fixture.executable), &["stdin"], Some(&fixture.dir), Some(json)).unwrap();
        assert_eq!(typed(out).unwrap(), json);
        let out = execute(Some(&fixture.executable), &["stdin"], Some(&fixture.dir), None).unwrap();
        assert_eq!(typed(out).unwrap(), "");
        let out = execute(Some(&fixture.executable), &["cwd"], Some(&fixture.dir), None).unwrap();
        assert_eq!(std::fs::canonicalize(typed(out).unwrap()).unwrap(), std::fs::canonicalize(&fixture.dir).unwrap());
    }

    #[test]
    fn nonzero_exit_preserves_signed_out_and_other_errors() {
        let fixture = fixture();
        let executable = &fixture.executable;
        assert_eq!(typed(execute(Some(executable), &["signed-out"], None, None).unwrap()), Err(GhError::SignedOut));
        assert_eq!(typed(execute(Some(executable), &["failure"], None, None).unwrap()), Err(GhError::Other("permission denied".into())));
    }

    #[test]
    fn failed_process_keeps_status_stdout_and_stderr_until_classification() {
        let fixture = fixture();
        let out = execute(Some(&fixture.executable), &["failure"], None, None).unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "partial output");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "permission denied");
        assert_eq!(typed(out), Err(GhError::Other("permission denied".into())));
    }

    #[test]
    fn board_accepts_valid_json_account_on_either_stream_despite_auth_failure() {
        let fixture = fixture();
        for which in ["auth-valid-stdout", "auth-valid-stderr"] {
            let out = execute(Some(&fixture.executable), &[which], None, None).unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(super::super::board::auth_login(&out).as_deref(), Some("valid-user"));
        }
    }

    #[test]
    fn failed_read_reports_both_streams() {
        let fixture = fixture();
        let out = execute(Some(&fixture.executable), &["failure"], None, None).unwrap();
        let message = output_from(out, &["pr", "list"]).unwrap_err().to_string();
        assert!(message.contains("partial output"), "{message}");
        assert!(message.contains("permission denied"), "{message}");
    }

    #[test]
    fn checked_commands_keep_both_streams_and_useful_failure_lines() {
        let fixture = fixture();
        let executable = &fixture.executable;
        assert_eq!(checked(execute(Some(executable), &["success"], None, None).unwrap()).unwrap(), "https://example.test/pr/1\ncreated");
        assert_eq!(
            checked(execute(Some(executable), &["failure"], None, None).unwrap()).unwrap_err().to_string(),
            "partial output\npermission denied"
        );
        assert_eq!(
            checked(execute(Some(executable), &["stdout-failure"], None, None).unwrap()).unwrap_err().to_string(),
            "cannot merge\nconflicting files"
        );
    }
}
