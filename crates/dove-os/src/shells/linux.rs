use std::path::{Path, PathBuf};

use super::{Shell, WslDistro};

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

/// Started from the desktop (a menu entry, a launcher): the session's
/// environment lacks what `~/.bashrc` or `~/.zshrc` add (nvm, pyenv, asdf,
/// mise). From a terminal, its environment stays as it is.
pub(super) fn adopt_login_env() {
    use std::io::IsTerminal as _;
    if super::desktop_launch(std::io::stdin().is_terminal(), std::env::var_os("TERM").as_deref()) {
        super::login::adopt();
    }
}

/// WSL exists only on Windows.
pub(super) fn wsl_distros() -> Vec<WslDistro> {
    Vec::new()
}

pub(super) fn wsl_home(_distro: &str) -> Option<String> {
    None
}
