//! A dove opened from Finder, the Dock or Spotlight is started by launchd and
//! gets launchd's environment: `PATH` is `/usr/bin:/bin:/usr/sbin:/sbin`, so
//! cargo, language servers, node and everything Homebrew or a version manager
//! installs would be missing from dove, its terminals and its agents. Such a
//! launch takes the environment the user's login shell sets up instead, the
//! one a terminal would have given it.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context;

/// A shell that takes longer (a prompt waiting for input, an rc file that
/// starts tmux) is given up on.
const TIMEOUT: Duration = Duration::from_secs(5);
/// Printed before the environment, so whatever the rc files print is skipped.
const MARKER: &[u8] = b"__DOVE_SHELL_ENV__";
/// Variables that describe the shell that printed the environment, not the
/// user's setup.
const SKIP: &[&[u8]] = &[b"PWD", b"OLDPWD", b"SHLVL", b"_"];

/// Take the login shell's environment when launchd started dove; keep
/// launchd's when the shell fails. Main calls this before any thread starts:
/// it changes the process environment.
pub fn adopt_if_launched_by_launchd() {
    if std::os::unix::process::parent_id() != 1 {
        return;
    }
    match login_shell_env() {
        Ok(vars) => {
            for (name, value) in vars {
                // SAFETY: no other thread runs yet, so nothing reads the
                // environment while it changes.
                unsafe { std::env::set_var(name, value) };
            }
        }
        Err(err) => log::warn!("keeping launchd's environment: {err:#}"),
    }
}

/// The environment `$SHELL -l -i` sets up, started in the home folder.
fn login_shell_env() -> anyhow::Result<Vec<(OsString, OsString)>> {
    let shell = std::env::var_os("SHELL").filter(|shell| !shell.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let home = dove_home::home_dir().context("no home folder")?;
    // The output goes to a file, not a pipe: waiting on a full pipe would
    // hang, and reading it alongside would need a thread.
    let out_path = std::env::temp_dir().join(format!("dove-shell-env-{}", std::process::id()));
    let out = std::fs::File::create(&out_path).with_context(|| format!("creating {}", out_path.display()))?;
    let result = run(&shell, &home, out).and_then(|()| {
        let output = std::fs::read(&out_path).with_context(|| format!("reading {}", out_path.display()))?;
        parse(&output).with_context(|| format!("{} printed no environment", shell.display()))
    });
    let _ = std::fs::remove_file(&out_path);
    result
}

/// Run the login shell with `out` as its standard output, within `TIMEOUT`.
fn run(shell: &OsString, home: &std::path::Path, out: std::fs::File) -> anyhow::Result<()> {
    let command = format!("printf '%s' {}; /usr/bin/env -0", String::from_utf8_lossy(MARKER));
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &command])
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", shell.display()))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "{} exited with {status}", shell.display());
            return Ok(());
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("{} took over {}s", shell.display(), TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The variables after `MARKER` in `env -0` output; `None` without the
/// marker or a `PATH`.
fn parse(output: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let start = output.windows(MARKER.len()).position(|window| window == MARKER)? + MARKER.len();
    let vars: Vec<(OsString, OsString)> = output[start..]
        .split(|&byte| byte == 0)
        .filter_map(|entry| {
            let equals = entry.iter().position(|&byte| byte == b'=')?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            (!name.is_empty() && !SKIP.contains(&name))
                .then(|| (OsString::from_vec(name.to_vec()), OsString::from_vec(value.to_vec())))
        })
        .collect();
    vars.iter().any(|(name, _)| name == "PATH").then_some(vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_skips_rc_output_and_the_shells_own_variables() {
        let output = b"Last login: today\n\x1b[1mwelcome\x1b[0m\n__DOVE_SHELL_ENV__PATH=/opt/homebrew/bin:/usr/bin\0\
            PWD=/Users/me\0GREETING=a=b\nc\0SHLVL=2\0_=/usr/bin/env\0";
        let vars = parse(output).unwrap();
        assert_eq!(
            vars,
            vec![
                (OsString::from("PATH"), OsString::from("/opt/homebrew/bin:/usr/bin")),
                (OsString::from("GREETING"), OsString::from("a=b\nc")),
            ]
        );
    }

    #[test]
    fn parse_rejects_output_without_the_marker_or_a_path() {
        assert_eq!(parse(b"PATH=/usr/bin\0"), None);
        assert_eq!(parse(b"__DOVE_SHELL_ENV__HOME=/Users/me\0"), None);
    }
}
