//! The user's home folder and dove's data folders, the one place every dove
//! crate finds them.
//!
//! `dirs` asks Windows for the profile and app-data folders (known folders)
//! and ignores `USERPROFILE` and `APPDATA`, so a test instance launched with a
//! fake profile would still read the real `~/.ssh`, `~/.gitconfig`,
//! `%APPDATA%\dove` and so on. `DOVE_HOME` (set by the test harnesses)
//! replaces the home folder, and the data folders sit under it where the
//! platform puts them (`AppData\Roaming`, `AppData\Local`, `.config`,
//! `.local/share`, `Library/Application Support`): the same folders the
//! automation harness points `APPDATA` and `LOCALAPPDATA` at. Without it, a
//! set `APPDATA` / `LOCALAPPDATA` comes next on Windows, then the system's
//! lookup.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// The variable a test harness sets to give dove a home folder of its own.
pub const OVERRIDE: &str = "DOVE_HOME";

/// Environment variable selecting an isolated Dove profile (`--profile <name>`).
pub const PROFILE_ENV: &str = "DOVE_PROFILE";

static ACTIVE_PROFILE: Mutex<Option<String>> = Mutex::new(None);

/// Returns true for Windows reserved device names (`CON`, `PRN`, `AUX`,
/// `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, case-insensitive).
fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate a profile name: non-empty, at most 64 characters, does not start
/// with `-`, not a Windows reserved device name, and contains only ASCII
/// letters, digits, `-`, or `_` (never a path separator or `..`).
pub fn validate_profile_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("profile name must not be empty".to_owned());
    }
    if trimmed.len() > 64 {
        return Err("profile name must be at most 64 characters".to_owned());
    }
    if trimmed.starts_with('-') {
        return Err(format!("invalid profile name `{name}`: must not start with `-`"));
    }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("invalid profile name `{name}`: use only letters, digits, `-`, and `_`"));
    }
    if is_windows_reserved_name(trimmed) {
        return Err(format!("invalid profile name `{name}`: reserved device name on Windows"));
    }
    Ok(trimmed)
}

/// Validate `DOVE_PROFILE` from the environment if set (and no explicit
/// `--profile` override is already active), allowing callers to fail fast at
/// startup instead of silently falling back to the unisolated default profile.
pub fn validate_env_profile() -> Result<Option<String>, String> {
    if let Some(name) = ACTIVE_PROFILE.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        return Ok(Some(name));
    }
    match std::env::var(PROFILE_ENV) {
        Ok(raw) if !raw.is_empty() => validate_profile_name(&raw).map(|valid| Some(valid.to_owned())),
        _ => Ok(None),
    }
}

/// Set the active profile for this process (`--profile <name>`), isolating
/// configuration, ephemeral state, sessions, and credentials under
/// `<config>/dove/profiles/<name>/` and `<data>/dove/profiles/<name>/`.
pub fn set_profile(name: &str) -> Result<(), String> {
    let valid = validate_profile_name(name)?;
    *ACTIVE_PROFILE.lock().unwrap_or_else(PoisonError::into_inner) = Some(valid.to_owned());
    Ok(())
}

/// Clear the process-wide profile override (used in tests).
#[cfg(test)]
pub fn clear_profile() {
    *ACTIVE_PROFILE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// The active profile name, if set via [`set_profile`] or `DOVE_PROFILE`.
pub fn active_profile() -> Option<String> {
    if let Some(name) = ACTIVE_PROFILE.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        return Some(name);
    }
    std::env::var(PROFILE_ENV).ok().and_then(|raw| validate_profile_name(&raw).ok().map(str::to_owned))
}

/// Dove's configuration root (`<config>/dove`, or
/// `<config>/dove/profiles/<name>` when a profile is active).
pub fn dove_config_root() -> Option<PathBuf> {
    let base = config_dir()?.join("dove");
    Some(match active_profile() {
        Some(name) => base.join("profiles").join(name),
        None => base,
    })
}

/// Dove's ephemeral data root (`<data>/dove`, or
/// `<data>/dove/profiles/<name>` when a profile is active).
pub fn dove_data_root() -> Option<PathBuf> {
    let base = data_dir()?.join("dove");
    Some(match active_profile() {
        Some(name) => base.join("profiles").join(name),
        None => base,
    })
}

/// `DOVE_HOME` when it is set and not empty.
pub fn overridden() -> Option<PathBuf> {
    set(OVERRIDE, &|name| std::env::var_os(name))
}

/// The user's home folder: `DOVE_HOME` when set, else the system's.
pub fn home_dir() -> Option<PathBuf> {
    overridden().or_else(dirs::home_dir)
}

/// The roaming configuration folder dove keeps its settings and agent data
/// in (`%APPDATA%`, `~/.config`, `~/Library/Application Support`).
pub fn config_dir() -> Option<PathBuf> {
    data_folder(Folder::Config, &|name| std::env::var_os(name))
}

/// [`config_dir`] of the dove installed on this computer, also under
/// `DOVE_HOME`: where its saved logins are. Everything else a test instance
/// reads comes from [`config_dir`].
pub fn installed_config_dir() -> Option<PathBuf> {
    if overridden().is_some() { dirs::config_dir() } else { config_dir() }
}

/// The roaming data folder (`%APPDATA%`, `~/.local/share`,
/// `~/Library/Application Support`).
pub fn data_dir() -> Option<PathBuf> {
    data_folder(Folder::Data, &|name| std::env::var_os(name))
}

/// The machine-local data folder for large or re-downloadable files
/// (`%LOCALAPPDATA%`, `~/.local/share`, `~/Library/Application Support`).
pub fn data_local_dir() -> Option<PathBuf> {
    data_folder(Folder::Local, &|name| std::env::var_os(name))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Folder {
    Config,
    Data,
    Local,
}

type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Variable `name` when it is set and not empty.
fn set(name: &str, env: Env) -> Option<PathBuf> {
    env(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// `folder`: under `DOVE_HOME`, else (Windows) the variable the harness sets,
/// else the system's.
fn data_folder(folder: Folder, env: Env) -> Option<PathBuf> {
    if let Some(home) = set(OVERRIDE, env) {
        return Some(under_home(&home, folder));
    }
    if cfg!(windows) {
        let name = if folder == Folder::Local { "LOCALAPPDATA" } else { "APPDATA" };
        if let Some(dir) = set(name, env).filter(|dir| dir.is_absolute()) {
            return Some(dir);
        }
    }
    match folder {
        Folder::Config => dirs::config_dir(),
        Folder::Data => dirs::data_dir(),
        Folder::Local => dirs::data_local_dir(),
    }
}

/// Where the platform keeps `folder` inside a home folder.
fn under_home(home: &Path, folder: Folder) -> PathBuf {
    if cfg!(windows) {
        home.join("AppData").join(if folder == Folder::Local { "Local" } else { "Roaming" })
    } else if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if folder == Folder::Config {
        home.join(".config")
    } else {
        home.join(".local").join("share")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| vars.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
    }

    #[test]
    fn dove_home_comes_before_every_other_lookup() {
        let home = std::env::temp_dir().join("dove-home-test");
        let home_text = home.to_str().unwrap();
        let elsewhere = std::env::temp_dir().join("elsewhere");
        let elsewhere = elsewhere.to_str().unwrap();
        let vars = [(OVERRIDE, home_text), ("APPDATA", elsewhere), ("LOCALAPPDATA", elsewhere)];
        for folder in [Folder::Config, Folder::Data, Folder::Local] {
            let dir = data_folder(folder, &env(&vars)).unwrap();
            assert_eq!(dir, under_home(&home, folder));
            assert!(dir.starts_with(&home), "{} is not under {}", dir.display(), home.display());
        }
        if cfg!(windows) {
            // The folders the automation harness points APPDATA / LOCALAPPDATA at.
            assert_eq!(data_folder(Folder::Config, &env(&vars)), Some(home.join("AppData").join("Roaming")));
            assert_eq!(data_folder(Folder::Local, &env(&vars)), Some(home.join("AppData").join("Local")));
        }
    }

    #[test]
    fn an_empty_dove_home_is_not_set() {
        let vars = [(OVERRIDE, "")];
        assert_eq!(set(OVERRIDE, &env(&vars)), None);
        assert_eq!(data_folder(Folder::Config, &env(&vars)), dirs::config_dir());
    }

    #[cfg(windows)]
    #[test]
    fn appdata_comes_before_the_known_folder() {
        let roaming = std::env::temp_dir().join("roaming");
        let local = std::env::temp_dir().join("local");
        let vars = [("APPDATA", roaming.to_str().unwrap()), ("LOCALAPPDATA", local.to_str().unwrap())];
        assert_eq!(data_folder(Folder::Config, &env(&vars)).as_ref(), Some(&roaming));
        assert_eq!(data_folder(Folder::Data, &env(&vars)).as_ref(), Some(&roaming));
        assert_eq!(data_folder(Folder::Local, &env(&vars)).as_ref(), Some(&local));
        // A relative one is ignored.
        assert_eq!(data_folder(Folder::Config, &env(&[("APPDATA", "AppData")])), dirs::config_dir());
    }

    #[test]
    fn profile_names_validate_and_isolate_roots() {
        assert!(validate_profile_name("work").is_ok());
        assert!(validate_profile_name("client-alpha_2").is_ok());
        assert!(validate_profile_name("").is_err());
        assert!(validate_profile_name("../escape").is_err());
        assert!(validate_profile_name("a/b").is_err());
        assert!(validate_profile_name("--new-instance").is_err());
        assert!(validate_profile_name("-x").is_err());
        assert!(validate_profile_name("CON").is_err());
        assert!(validate_profile_name("nul").is_err());
        assert!(validate_profile_name("Com1").is_err());
        assert!(validate_profile_name("lpt9").is_err());

        set_profile("work-test").unwrap();
        assert_eq!(active_profile().as_deref(), Some("work-test"));
        let cfg = dove_config_root().unwrap();
        let data = dove_data_root().unwrap();
        assert!(cfg.ends_with(Path::new("dove").join("profiles").join("work-test")), "got {}", cfg.display());
        assert!(data.ends_with(Path::new("dove").join("profiles").join("work-test")), "got {}", data.display());
        clear_profile();
        assert_eq!(active_profile(), None);
    }
}
