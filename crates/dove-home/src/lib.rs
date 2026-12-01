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
};

/// The variable a test harness sets to give dove a home folder of its own.
pub const OVERRIDE: &str = "DOVE_HOME";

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
}
