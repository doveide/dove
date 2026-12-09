//! The user's own git settings that dove shows and changes (Settings › Git
//! and GitHub): who commits (`user.name`, `user.email`), signing commits
//! with an SSH key, and the branch new repositories start on. They are read
//! with `git config --global --includes` and written with `git config
//! --global`, so dove sees the values git in a terminal does.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::cli;

/// The branch dove starts new repositories on when git's
/// `init.defaultBranch` says nothing.
pub const DEFAULT_BRANCH: &str = "main";

/// Where git runs for global settings: any folder will do, and the user's
/// home is never a repository whose local config could answer instead.
fn anywhere() -> PathBuf {
    std::env::temp_dir()
}

/// The user's home as git finds it: `HOME`, else (on Windows) `USERPROFILE`.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()))
        .map(PathBuf::from)
}

/// How [`global`] reads: the global file and the files it includes
/// (`[include]`, `[includeIf]`), as git itself reads them.
const GET_GLOBAL: [&str; 4] = ["config", "--global", "--includes", "--get"];

/// A global git setting, `None` when it isn't set.
pub fn global(key: &str) -> Option<String> {
    // `--get` exits 1 for a key that isn't set: that's `None`, not an error.
    let value = cli::git(&anywhere(), &[&GET_GLOBAL[..], &[key]].concat()).ok()?;
    let value = value.trim_end_matches(['\r', '\n']);
    (!value.is_empty()).then(|| value.to_owned())
}

/// Set a global git setting; an empty `value` removes it.
pub fn set_global(key: &str, value: &str) -> Result<()> {
    let value = value.trim();
    if value.is_empty() {
        return unset_global(key);
    }
    cli::git(&anywhere(), &["config", "--global", key, value]).map(drop)
}

/// Remove a global git setting; one that isn't set is already gone. One set
/// in a file the global one includes stays: only that file can change it.
pub fn unset_global(key: &str) -> Result<()> {
    if cli::git(&anywhere(), &["config", "--global", "--get", key]).is_err() {
        return Ok(());
    }
    cli::git(&anywhere(), &["config", "--global", "--unset-all", key]).map(drop)
}

/// Whether `value` reads as true the way git reads a boolean.
fn truthy(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")
}

/// Whether an email address looks like one: something, an @, something.
pub fn valid_email(email: &str) -> bool {
    let email = email.trim();
    match email.split_once('@') {
        Some((user, host)) => !user.is_empty() && !host.is_empty() && !host.contains('@') && !email.contains(char::is_whitespace),
        None => false,
    }
}

/// Whether commits are signed (`commit.gpgsign`), everywhere.
pub fn signing() -> bool {
    global("commit.gpgsign").is_some_and(|value| truthy(&value))
}

/// Whether commits made in `root` are signed: its own config wins over the
/// global one, as git decides.
pub fn signing_in(root: &Path) -> bool {
    cli::git(root, &["config", "--get", "commit.gpgsign"]).is_ok_and(|value| truthy(&value))
}

/// The public keys `ssh-keygen` makes by default, most preferred first.
const SSH_KEYS: [&str; 5] = ["id_ed25519.pub", "id_ed25519_sk.pub", "id_ecdsa.pub", "id_ecdsa_sk.pub", "id_rsa.pub"];

/// The user's SSH public key under `home/.ssh`, if they have one.
pub fn ssh_public_key(home: &Path) -> Option<PathBuf> {
    let dir = home.join(".ssh");
    SSH_KEYS.iter().map(|name| dir.join(name)).find(|path| path.is_file())
}

/// Sign every commit: `commit.gpgsign`. A key already set for GPG or X.509
/// (`user.signingkey` without `gpg.format ssh`, or another `gpg.format`)
/// stays as it is; otherwise commits are signed with the user's SSH key:
/// `gpg.format ssh` and the key as `user.signingkey` (one already set for
/// SSH stays). Returns the key used.
pub fn sign_with_ssh() -> Result<String> {
    let format = global("gpg.format");
    let current = global("user.signingkey");
    if keeps_its_signer(format.as_deref(), current.as_deref()) {
        set_global("commit.gpgsign", "true")?;
        return Ok(current.unwrap_or_default());
    }
    let key = match current.filter(|_| format.as_deref() == Some("ssh")) {
        Some(key) => key,
        None => {
            let Some(path) = home().as_deref().and_then(ssh_public_key) else {
                bail!("You have no SSH key in ~/.ssh. Make one with `ssh-keygen -t ed25519`, then turn this on.");
            };
            path.to_string_lossy().replace('\\', "/")
        }
    };
    set_global("gpg.format", "ssh")?;
    set_global("user.signingkey", &key)?;
    set_global("commit.gpgsign", "true")?;
    Ok(key)
}

/// Whether signing set up for GPG or X.509 is kept as it is: `gpg.format`
/// says so, or a key is set and no format (GPG is git's default).
fn keeps_its_signer(format: Option<&str>, key: Option<&str>) -> bool {
    match format {
        Some(format) => format != "ssh",
        None => key.is_some(),
    }
}

/// Stop signing commits. The key and format stay for the next time. When
/// a file the global one includes still turns signing on, the global file
/// turns it off.
pub fn stop_signing() -> Result<()> {
    unset_global("commit.gpgsign")?;
    if signing() {
        cli::git(&anywhere(), &["config", "--global", "commit.gpgsign", "false"])?;
    }
    Ok(())
}

/// The branch new repositories start on.
pub fn default_branch() -> String {
    global("init.defaultBranch").unwrap_or_else(|| DEFAULT_BRANCH.to_owned())
}

/// Why `name` can't be a branch's name, in plain words; `None` when it can.
pub fn branch_name_problem(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Some("A branch needs a name.");
    }
    if name.contains(char::is_whitespace) {
        return Some("A branch name has no spaces.");
    }
    let bad_char = name.chars().any(|ch| ch.is_control() || matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\'));
    let bad_part = name.split('/').any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"));
    if bad_char || bad_part || name.contains("..") || name.contains("@{") || name.ends_with('.') || name == "@" || name.starts_with('-') {
        return Some("Git can't name a branch that.");
    }
    None
}

/// Make `name` the branch new repositories start on (`init.defaultBranch`).
pub fn set_default_branch(name: &str) -> Result<()> {
    if let Some(problem) = branch_name_problem(name) {
        bail!("{problem}");
    }
    set_global("init.defaultBranch", name.trim())
}

/// Whether the repository at `root` has a remote on github.com.
pub fn on_github(root: &Path) -> bool {
    cli::git(root, &["config", "--get-regexp", r"^remote\..*\.url$"]).is_ok_and(|urls| urls.to_ascii_lowercase().contains("github.com"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_need_one_at_with_something_on_each_side() {
        assert!(valid_email("sz@example.com"));
        assert!(valid_email(" sz@example.com "));
        assert!(!valid_email("sz.example.com"));
        assert!(!valid_email("@example.com"));
        assert!(!valid_email("sz@"));
        assert!(!valid_email("s z@example.com"));
        assert!(!valid_email("a@b@c"));
    }

    #[test]
    fn branch_names_follow_gits_rules() {
        for good in ["main", "trunk", "release/1.0", "feat/gutter-debounce"] {
            assert_eq!(branch_name_problem(good), None, "{good}");
        }
        for bad in ["", "my branch", "a..b", "x.lock", "-x", "a/", "/a", ".hidden", "a~1", "what?", "a@{1}", "end."] {
            assert!(branch_name_problem(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn the_preferred_ssh_key_is_found() {
        let home = std::env::temp_dir().join(format!("dove-git-config-ssh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        assert_eq!(ssh_public_key(&home), None);
        std::fs::write(home.join(".ssh/id_rsa.pub"), "ssh-rsa AAAA").unwrap();
        assert_eq!(ssh_public_key(&home), Some(home.join(".ssh/id_rsa.pub")));
        std::fs::write(home.join(".ssh/id_ed25519.pub"), "ssh-ed25519 AAAA").unwrap();
        assert_eq!(ssh_public_key(&home), Some(home.join(".ssh/id_ed25519.pub")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn git_reads_booleans_its_way() {
        assert!(truthy("true") && truthy("Yes") && truthy("on") && truthy("1"));
        assert!(!truthy("false") && !truthy("0") && !truthy(""));
    }

    #[test]
    fn turning_signing_on_keeps_a_gpg_or_x509_key() {
        assert!(keeps_its_signer(None, Some("ABCD1234")), "a GPG key, git's default format");
        assert!(keeps_its_signer(Some("openpgp"), None), "GPG's own default key");
        assert!(keeps_its_signer(Some("x509"), Some("0x1234")));
        assert!(!keeps_its_signer(Some("ssh"), Some("~/.ssh/id_ed25519.pub")));
        assert!(!keeps_its_signer(None, None), "nothing set up: the SSH key");
    }

    #[test]
    fn global_settings_are_read_through_included_files() {
        let dir = std::env::temp_dir().join(format!("dove-git-config-include-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("work.gitconfig"), "[init]\n\tdefaultBranch = trunk\n").unwrap();
        std::fs::write(dir.join("gitconfig"), "[include]\n\tpath = work.gitconfig\n").unwrap();
        let read = cli::command("git", &dir).env("GIT_CONFIG_GLOBAL", dir.join("gitconfig")).args(GET_GLOBAL).arg("init.defaultBranch").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&read.stdout).trim(), "trunk");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
