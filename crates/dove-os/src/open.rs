//! Opening a terminal at a folder, running a command in a visible terminal, and the package manager to suggest installs with.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::Result;

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(all(unix, not(target_os = "macos")))]
use linux as imp;
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(windows)]
use windows as imp;

/// Open a terminal window titled `title` running `program args` (a sign-in
/// that asks questions), and return once it is up. The window closes when
/// the program succeeds and waits for a key when it fails, so the error can
/// be read. Windows opens a console, macOS Terminal, Linux the desktop's
/// terminal (`x-terminal-emulator`, GNOME Terminal, Konsole...).
pub fn start_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<()> {
    imp::start_in_terminal(title, program, args)
}

/// [`start_in_terminal`], then wait until the program ends (an installer
/// showing its progress there): `Ok(true)` when it exited with status 0,
/// `Ok(false)` when it failed or its window was closed first. Blocking:
/// call it off the UI thread.
pub fn run_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<bool> {
    imp::run_in_terminal(title, program, args)
}

/// The package managers dove can install a toolchain with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Winget,
    Brew,
    Apt,
    Dnf,
    Pacman,
    Zypper,
}

impl PackageManager {
    /// The program, as typed: `winget`, `brew`, `apt-get`...
    pub fn program(self) -> &'static str {
        match self {
            PackageManager::Winget => "winget",
            PackageManager::Brew => "brew",
            PackageManager::Apt => "apt-get",
            PackageManager::Dnf => "dnf",
            PackageManager::Pacman => "pacman",
            PackageManager::Zypper => "zypper",
        }
    }

    /// What the user calls it: winget, Homebrew, apt...
    pub fn name(self) -> &'static str {
        match self {
            PackageManager::Winget => "winget",
            PackageManager::Brew => "Homebrew",
            PackageManager::Apt => "apt",
            PackageManager::Dnf => "dnf",
            PackageManager::Pacman => "pacman",
            PackageManager::Zypper => "zypper",
        }
    }

    /// Whether it installs for the whole system, so `sudo` (a password)
    /// runs it.
    pub fn needs_root(self) -> bool {
        !matches!(self, PackageManager::Winget | PackageManager::Brew)
    }

    /// `package`'s id here; `None` when this manager doesn't have it.
    pub fn id(self, package: &Package) -> Option<&'static str> {
        let id = match self {
            PackageManager::Winget => package.winget,
            PackageManager::Brew => package.brew,
            PackageManager::Apt => package.apt,
            PackageManager::Dnf => package.dnf,
            PackageManager::Pacman => package.pacman,
            PackageManager::Zypper => package.zypper,
        };
        (!id.is_empty()).then_some(id)
    }

    /// The arguments that install `id` (one id, or several separated by
    /// spaces) without asking more than a password.
    fn install_args(self, id: &str, unattended: bool) -> Vec<String> {
        let args: &[&str] = match self {
            PackageManager::Winget if unattended => {
                &["install", "-e", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--id"]
            }
            PackageManager::Winget => &["install", "-e", "--accept-package-agreements", "--accept-source-agreements", "--id"],
            PackageManager::Brew => &["install"],
            PackageManager::Apt | PackageManager::Dnf => &["install", "-y"],
            PackageManager::Pacman => &["-S", "--needed", "--noconfirm"],
            PackageManager::Zypper => &["--non-interactive", "install"],
        };
        args.iter().copied().chain(id.split_whitespace()).map(str::to_owned).collect()
    }
}

/// A package as each manager names it; an empty id where a manager doesn't
/// have it, several separated by spaces where it splits one (`nodejs npm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package {
    /// What the user calls it ("LLVM", "GitHub CLI").
    pub name: &'static str,
    pub winget: &'static str,
    pub brew: &'static str,
    pub apt: &'static str,
    pub dnf: &'static str,
    pub pacman: &'static str,
    pub zypper: &'static str,
}

/// The package manager this machine has: winget on Windows, Homebrew on
/// macOS, the distribution's on Linux (apt, dnf, pacman, zypper); `None`
/// without one.
pub fn package_manager() -> Option<(PackageManager, PathBuf)> {
    imp::PACKAGE_MANAGERS
        .iter()
        .find_map(|manager| crate::paths::find_program(manager.program()).map(|path| (*manager, path)))
}

/// A command that installs a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub manager: PackageManager,
    /// The package manager, or `sudo` in front of it.
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Install {
    /// Whether it asks for a password (`sudo`): run it in a terminal, never
    /// hidden.
    pub fn needs_password(&self) -> bool {
        self.manager.needs_root() && self.program.file_stem().is_some_and(|stem| stem == "sudo")
    }
}

/// As typed: `sudo apt-get install -y clang`, `winget install ... --id LLVM.LLVM`.
impl fmt::Display for Install {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let program = if self.needs_password() { "sudo" } else { self.manager.program() };
        f.write_str(program)?;
        for arg in &self.args {
            write!(f, " {arg}")?;
        }
        Ok(())
    }
}

/// How this machine's package manager installs `package`; `None` without a
/// package manager or when it lacks the package. `unattended` keeps
/// installers from showing windows of their own (winget's `--silent`), for
/// an install that runs hidden.
pub fn install_command(package: &Package, unattended: bool) -> Option<Install> {
    let (manager, path) = package_manager()?;
    let id = manager.id(package)?;
    Some(install_for(manager, path, id, unattended, crate::paths::which("sudo"), is_root()))
}

fn install_for(manager: PackageManager, path: PathBuf, id: &str, unattended: bool, sudo: Option<PathBuf>, root: bool) -> Install {
    let mut args = manager.install_args(id, unattended);
    let program = match sudo {
        Some(sudo) if manager.needs_root() && !root => {
            args.insert(0, path.to_string_lossy().into_owned());
            sudo
        }
        _ => path,
    };
    Install { manager, program, args }
}

#[cfg(unix)]
fn is_root() -> bool {
    // SAFETY: `geteuid` only reads the process's credentials.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(windows)]
fn is_root() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const GH: Package = Package { name: "GitHub CLI", winget: "GitHub.cli", brew: "gh", apt: "gh", dnf: "gh", pacman: "github-cli", zypper: "" };

    #[test]
    fn installs_name_the_package_as_each_manager_does() {
        assert_eq!(PackageManager::Pacman.id(&GH), Some("github-cli"));
        assert_eq!(PackageManager::Zypper.id(&GH), None);
        let winget = install_for(PackageManager::Winget, "winget".into(), "GitHub.cli", false, None, false);
        assert_eq!(winget.to_string(), "winget install -e --accept-package-agreements --accept-source-agreements --id GitHub.cli");
        assert!(!winget.needs_password());
        let silent = install_for(PackageManager::Winget, "winget".into(), "LLVM.LLVM", true, Some("sudo".into()), false);
        assert!(silent.args.contains(&"--silent".to_owned()) && silent.program == Path::new("winget"));
        let brew = install_for(PackageManager::Brew, "/opt/homebrew/bin/brew".into(), "gh", false, Some("/usr/bin/sudo".into()), false);
        assert_eq!((brew.to_string(), brew.needs_password()), ("brew install gh".to_owned(), false));
    }

    #[test]
    fn system_package_managers_run_through_sudo_unless_root() {
        let apt = install_for(PackageManager::Apt, "/usr/bin/apt-get".into(), "gh", false, Some("/usr/bin/sudo".into()), false);
        assert_eq!(apt.program, Path::new("/usr/bin/sudo"));
        assert_eq!(apt.args, ["/usr/bin/apt-get", "install", "-y", "gh"]);
        assert_eq!(apt.to_string(), "sudo /usr/bin/apt-get install -y gh");
        assert!(apt.needs_password());
        let root = install_for(PackageManager::Pacman, "/usr/bin/pacman".into(), "github-cli", false, Some("/usr/bin/sudo".into()), true);
        assert_eq!(root.program, Path::new("/usr/bin/pacman"));
        assert_eq!(root.to_string(), "pacman -S --needed --noconfirm github-cli");
        assert!(!root.needs_password());
    }
}
