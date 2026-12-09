use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use super::{Shell, WslDistro};
use crate::{Error, Result};

pub(super) fn list() -> Vec<Shell> {
    super::unix_list(&std::fs::read_to_string("/etc/shells").unwrap_or_default())
}

pub(super) fn default() -> Shell {
    super::unix_default()
}

pub(super) fn bash() -> Option<PathBuf> {
    Some(super::unix_bash())
}

/// Windows PowerShell exists only on Windows.
pub(super) fn windows_powershell() -> Option<PathBuf> {
    None
}

pub(super) fn powershell_history(home: &Path) -> Option<PathBuf> {
    Some(super::unix_powershell_history(home))
}

/// WSL exists only on Windows.
pub(super) fn wsl_distros() -> Vec<WslDistro> {
    Vec::new()
}

pub(super) fn wsl_home(_distro: &str) -> Option<String> {
    None
}

/// A shell that takes longer (a prompt waiting for input, an rc file that
/// starts tmux) is given up on.
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn adopt_login_env() {
    if std::os::unix::process::parent_id() != 1 {
        return;
    }
    match login_shell_env() {
        Ok(vars) => {
            for (name, value) in vars {
                // SAFETY: the caller runs this before any other thread
                // starts, so nothing reads the environment while it changes.
                unsafe { std::env::set_var(name, value) };
            }
        }
        Err(err) => log::warn!("keeping launchd's environment: {err}"),
    }
}

/// The environment `$SHELL -l -i` sets up, started in the home folder.
fn login_shell_env() -> Result<Vec<(OsString, OsString)>> {
    let shell = super::unix_default().program;
    let home = crate::paths::home_dir().ok_or(Error::Unsupported("a home folder"))?;
    // The output goes to a file, not a pipe: waiting on a full pipe would
    // hang, and reading it alongside would need a thread.
    let out_path = std::env::temp_dir().join(format!("dove-shell-env-{}", std::process::id()));
    let out = std::fs::File::create(&out_path)?;
    let result = run(&shell, &home, out).and_then(|()| {
        let output = std::fs::read(&out_path)?;
        parse(&output).ok_or_else(|| Error::Os(format!("{} printed no environment", shell.display())))
    });
    let _ = std::fs::remove_file(&out_path);
    result
}

/// Run the login shell with `out` as its standard output, within `TIMEOUT`.
fn run(shell: &Path, home: &Path, out: std::fs::File) -> Result<()> {
    let command = format!("printf '%s' {}; /usr/bin/env -0", String::from_utf8_lossy(MARKER));
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", &command])
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| Error::Os(format!("starting {}: {err}", shell.display())))?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() { Ok(()) } else { Err(Error::Os(format!("{} exited with {status}", shell.display()))) };
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Os(format!("{} took over {}s", shell.display(), TIMEOUT.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Printed before the environment, so whatever the rc files print is skipped.
const MARKER: &[u8] = b"__DOVE_SHELL_ENV__";
/// Variables that describe the shell that printed the environment, not the
/// user's setup.
const SKIP: &[&[u8]] = &[b"PWD", b"OLDPWD", b"SHLVL", b"_"];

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

    /// A stand-in login shell, called as `shell -l -i -c <line>`, prints
    /// what an rc file might, sets a variable and runs the line: `run` and
    /// `parse` read what it set and skip the rest.
    #[test]
    fn a_login_shells_environment_is_read_past_what_its_rc_files_print() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("dove-os-shell-env-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let shell = root.join("shell");
        std::fs::write(&shell, "#!/bin/sh\necho 'Last login: today'\nexport DOVE_RC_SET=yes\nexec /bin/sh -c \"$4\"\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = root.join("out");
        let result = run(&shell, &root, std::fs::File::create(&out).unwrap());
        let output = std::fs::read(&out).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        result.unwrap();
        let vars = parse(&output).expect("an environment with a PATH");
        assert!(vars.contains(&(OsString::from("DOVE_RC_SET"), OsString::from("yes"))), "{vars:?}");
        assert!(!vars.iter().any(|(name, _)| name == "PWD"), "{vars:?}");
    }
}
