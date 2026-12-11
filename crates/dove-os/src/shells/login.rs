//! The environment the user's login shell sets up, for a dove the desktop
//! started (macOS: launchd; Linux: a desktop entry), whose environment
//! lacks what the shell's startup files add to `PATH` and the rest.

use std::{
    ffi::OsString,
    os::unix::{
        ffi::{OsStrExt as _, OsStringExt as _},
        fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};

use crate::{Error, Result};

/// A shell that takes longer (a prompt waiting for input, an rc file that
/// starts tmux) is given up on.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How long a cached desktop login-shell environment is reused before a
/// background refresh updates it (#498).
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Set when [`adopt`] loaded a stale cache; cleared when [`refresh_if_stale`]
/// spawns the background refresh helper after CLI/handoff exits are ruled out.
static STALE_NEEDS_REFRESH: AtomicBool = AtomicBool::new(false);

/// Take the login shell's environment; the one dove started with stays when
/// the shell fails. Before any thread starts: it changes the process
/// environment.
///
/// Desktop launches first check a user-private (`0600`) cache of safe,
/// non-secret toolchain/locale variables (`PATH`, `LANG`, `HOMEBREW_*`, etc.)
/// keyed on `$SHELL` and shell rc mtimes so cold launches don't block
/// waiting on `$SHELL -l -i` before opening a window.
pub(super) fn adopt() {
    if let Some((vars, fresh)) = read_cached_env() {
        apply_vars(vars);
        if !fresh {
            STALE_NEEDS_REFRESH.store(true, Ordering::Release);
        }
        return;
    }
    match login_shell_env() {
        Ok(vars) => {
            write_cached_env(&vars);
            apply_vars(vars);
        }
        Err(err) => log::warn!("keeping the environment dove started with: {err}"),
    }
}

/// Spawn a detached background refresh of the login-shell env cache if
/// [`adopt`] loaded a stale entry.
pub(super) fn refresh_if_stale() {
    if !STALE_NEEDS_REFRESH.swap(false, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("dove-login-env-refresh".into()).spawn(|| {
        if let Ok(vars) = login_shell_env() {
            write_cached_env(&vars);
        }
    });
}

fn apply_vars(vars: Vec<(OsString, OsString)>) {
    for (name, value) in vars {
        // SAFETY: the caller runs this before any other thread
        // starts, so nothing reads the environment while it changes.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Whether `name` is safe to persist in the plaintext on-disk login-env cache.
/// Restricts cached variables to non-secret PATH/locale/toolchain locations and
/// explicitly excludes secrets (`*_KEY`, `*_TOKEN`, `*_SECRET`, etc.) and
/// dynamic-linker injection variables (`LD_*`, `DYLD_*`).
fn is_cacheable_var(name: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(name) else {
        return false;
    };
    let upper = s.to_ascii_uppercase();
    if upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.contains("PRELOAD")
        || upper.contains("INSERT_LIBRARIES")
        || upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("KEY")
        || upper.contains("PASS")
        || upper.contains("CRED")
        || upper.contains("COOKIE")
        || upper.contains("SESSION")
        || (upper.contains("AUTH") && upper != "SSH_AUTH_SOCK")
    {
        return false;
    }
    const EXACT: &[&str] = &[
        "PATH",
        "MANPATH",
        "INFOPATH",
        "LANG",
        "LANGUAGE",
        "TERM",
        "COLORTERM",
        "SHELL",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "EDITOR",
        "VISUAL",
        "PAGER",
        "GOPATH",
        "GOROOT",
        "GOMODCACHE",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "NVM_DIR",
        "FNM_DIR",
        "PYENV_ROOT",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "ASDF_DIR",
        "ASDF_DATA_DIR",
        "MISE_DATA_DIR",
        "VOLTA_HOME",
        "PNPM_HOME",
        "BUN_INSTALL",
        "DENO_INSTALL",
        "SDKROOT",
        "JAVA_HOME",
        "ANDROID_HOME",
        "ANDROID_SDK_ROOT",
        "FLUTTER_ROOT",
        "DOTNET_ROOT",
        "NIX_PROFILES",
        "NIX_SSL_CERT_FILE",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "REQUESTS_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
        "SSH_AUTH_SOCK",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
    ];
    if EXACT.contains(&s) {
        return true;
    }
    const PREFIXES: &[&str] = &["LC_", "HOMEBREW_", "RUSTUP_", "CARGO_", "UV_", "PIP_"];
    PREFIXES.iter().any(|p| s.starts_with(p))
}

fn cache_path() -> Option<PathBuf> {
    if let Some(dove_home) = std::env::var_os(dove_home::OVERRIDE).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dove_home).join(".cache").join("dove").join("login-env-v2.bin"));
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("dove").join("login-env-v2.bin"));
    }
    let home = crate::paths::home_dir()?;
    Some(home.join(".cache").join("dove").join("login-env-v2.bin"))
}

fn shell_fingerprint() -> String {
    let shell = super::unix_default().program;
    let mut latest_rc_mtime: u64 = 0;
    if let Some(home) = crate::paths::home_dir() {
        for rel in [".zshrc", ".zprofile", ".zshenv", ".bashrc", ".bash_profile", ".profile", ".config/fish/config.fish"] {
            if let Ok(meta) = std::fs::metadata(home.join(rel))
                && let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                latest_rc_mtime = latest_rc_mtime.max(dur.as_secs());
            }
        }
    }
    format!("shell={};rc_mtime={latest_rc_mtime}\n", shell.display())
}

fn read_cached_env() -> Option<(Vec<(OsString, OsString)>, bool)> {
    let path = cache_path()?;
    // Refuse symlinks, files owned by another user, or files readable/writable
    // by group/other so an attacker cannot poison PATH/env via the cache file.
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    // SAFETY: `geteuid` is always safe to call and has no invariants.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid || (meta.permissions().mode() & 0o077) != 0 {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let expected_fp = shell_fingerprint();
    let rest = bytes.strip_prefix(expected_fp.as_bytes())?;
    let vars: Vec<(OsString, OsString)> = parse(rest)?.into_iter().filter(|(name, _)| is_cacheable_var(name.as_bytes())).collect();
    if !vars.iter().any(|(name, _)| name == "PATH") {
        return None;
    }
    let fresh = meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age < CACHE_TTL);
    Some((vars, fresh))
}

fn write_cached_env(vars: &[(OsString, OsString)]) {
    let Some(path) = cache_path() else { return };
    let Some(parent) = path.parent() else { return };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let fp = shell_fingerprint();
    let mut buf = Vec::from(fp.as_bytes());
    buf.extend_from_slice(MARKER);
    for (name, value) in vars {
        if !is_cacheable_var(name.as_bytes()) {
            continue;
        }
        buf.extend_from_slice(name.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(value.as_bytes());
        buf.push(0);
    }
    let tmp = parent.join(format!("login-env-v2.tmp.{}", std::process::id()));
    let Ok(mut file) = std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp) else {
        return;
    };
    use std::io::Write as _;
    if file.write_all(&buf).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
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
            (!name.is_empty() && !SKIP.contains(&name)).then(|| (OsString::from_vec(name.to_vec()), OsString::from_vec(value.to_vec())))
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

    #[test]
    fn cache_allowlist_excludes_secrets_and_linker_vars() {
        for safe in ["PATH", "LANG", "LC_ALL", "HOMEBREW_PREFIX", "CARGO_HOME", "SSH_AUTH_SOCK", "NVM_DIR"] {
            assert!(is_cacheable_var(safe.as_bytes()), "{safe} should be cacheable");
        }
        for unsafe_var in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "DATABASE_PASSWORD",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "HOMEBREW_GITHUB_API_TOKEN",
            "CARGO_REGISTRY_TOKEN",
        ] {
            assert!(!is_cacheable_var(unsafe_var.as_bytes()), "{unsafe_var} must not be cached");
        }
    }
}
