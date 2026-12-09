//! What this OS calls the place keys are kept, for the words in the UI, and
//! a sign-in another app keeps where it can be read.

/// Whether the OS keyring keeps a secret for good: Windows Credential
/// Manager and the macOS Keychain do. On Linux the keyring crate's store is
/// the kernel's keyutils, gone at the next boot, and many sessions lack the
/// desktop's Secret Service, so a key is better kept in a private file.
pub const KEYRING_KEEPS: bool = cfg!(any(windows, target_os = "macos"));

/// Where dove's saved keys are, in words that follow "Stored in": Windows
/// Credential Manager, the macOS Keychain, and elsewhere the encrypted file
/// in dove's settings folder (dove-llm keeps the key to it in a file there:
/// [`KEYRING_KEEPS`]).
pub fn keychain_label() -> String {
    if !KEYRING_KEEPS {
        let folder = crate::paths::config_dir().map(|config| config.join("dove"));
        match folder {
            Some(folder) => format!("an encrypted file in {}", tilde(&folder)),
            None => "an encrypted file in dove's settings folder".to_owned(),
        }
    } else if cfg!(windows) {
        "Windows Credential Manager".to_owned()
    } else {
        "the macOS Keychain".to_owned()
    }
}

/// The value `key` app `app` keeps in its preferences, for picking up a
/// sign-in it already has: macOS' user defaults (`defaults read <app>
/// <key>`), `None` when unset. Elsewhere apps share no such store: `None`.
pub fn app_preference(app: &str, key: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let mut command = std::process::Command::new("/usr/bin/defaults");
    command.args(["read", app, key]).stdin(std::process::Stdio::null());
    let output = crate::spawn::quiet(&mut command).output().ok()?;
    let value = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !value.is_empty() && value != "(null)").then_some(value)
}

/// `path` with the home folder written as `~`.
fn tilde(path: &std::path::Path) -> String {
    match crate::paths::home_dir().and_then(|home| path.strip_prefix(home).ok().map(std::path::Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_folder_is_written_as_a_tilde() {
        let Some(home) = crate::paths::home_dir() else { return };
        assert_eq!(
            tilde(&home.join(".config").join("dove")),
            format!("~/{}", std::path::Path::new(".config").join("dove").to_string_lossy())
        );
        let elsewhere = std::path::Path::new("/elsewhere/dove");
        assert_eq!(tilde(elsewhere), elsewhere.to_string_lossy());
    }
}
