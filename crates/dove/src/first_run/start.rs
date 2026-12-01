//! Clone a repository, one of the first run's ways in: `git clone` into a
//! folder the user picks, then open it.

use std::path::{Path, PathBuf};

/// The folder `git clone` makes for `url`: its last path segment without
/// `.git`. Handles `https://host/owner/repo(.git)(/)`,
/// `git@host:owner/repo.git` and local paths. `None` when there is none.
pub fn repo_dir_name(url: &str) -> Option<String> {
    let url = url.trim().trim_end_matches(['/', '\\']);
    let last = url.rsplit(['/', '\\', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['<', '>', '"', '|', '?', '*'])
        && url.len() > name.len();
    valid.then(|| name.to_string())
}

/// Clone `url` into a new folder under `parent`. Blocking: call it off the
/// UI thread. The clone's folder, or git's last error line.
pub fn clone(url: &str, parent: &Path) -> Result<PathBuf, String> {
    let name = repo_dir_name(url).ok_or_else(|| "That doesn't look like a repository URL.".to_string())?;
    let target = parent.join(&name);
    if target.exists() {
        return Err(format!("{} already exists.", target.display()));
    }
    let git = crate::toolchains::find_program("git").ok_or_else(|| "git isn't installed.".to_string())?;
    let mut command = std::process::Command::new(git);
    command
        .arg("clone")
        .arg("--")
        .arg(url.trim())
        .arg(&target)
        .current_dir(parent)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|err| format!("couldn't run git: {err}"))?;
    if output.status.success() {
        return Ok(target);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.trim_start_matches("fatal: ").to_string())
        .unwrap_or_else(|| format!("git clone exited with {}", output.status));
    Err(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn clone_folder_names() {
        assert_eq!(repo_dir_name("https://github.com/example/widget.git").as_deref(), Some("widget"));
        assert_eq!(repo_dir_name("https://github.com/owner/kestrel/").as_deref(), Some("kestrel"));
        assert_eq!(repo_dir_name("git@github.com:owner/dove.git").as_deref(), Some("dove"));
        assert_eq!(repo_dir_name("  ssh://git@host:2222/srv/tools.git  ").as_deref(), Some("tools"));
        assert_eq!(repo_dir_name("C:\\src\\local-repo").as_deref(), Some("local-repo"));
        assert_eq!(repo_dir_name(""), None);
        assert_eq!(repo_dir_name("kestrel"), None);
        assert_eq!(repo_dir_name("https://host/.git"), None);
        assert_eq!(repo_dir_name("https://host/a/.."), None);
    }
}
