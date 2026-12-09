use std::{
    path::{Path, PathBuf},
    process::Command,
};

use super::{PackageManager, unix::Script};
use crate::{Error, Result};

pub(super) const PACKAGE_MANAGERS: &[PackageManager] =
    &[PackageManager::Apt, PackageManager::Dnf, PackageManager::Pacman, PackageManager::Zypper];

/// The terminal emulators tried, in order, and the arguments before the
/// command they run: `$TERMINAL` comes first (taking `-e`), then Debian's
/// `x-terminal-emulator` and `xdg-terminal-exec` (the desktop's choice),
/// then the usual ones: Ptyxis is Fedora's and Ubuntu's, GNOME Console
/// (`kgx`) GNOME's own.
const TERMINALS: &[(&str, &[&str])] = &[
    ("x-terminal-emulator", &["-e"]),
    ("xdg-terminal-exec", &[]),
    ("gnome-terminal", &["--"]),
    ("ptyxis", &["--"]),
    ("kgx", &["-e"]),
    ("konsole", &["-e"]),
    ("xfce4-terminal", &["-x"]),
    ("mate-terminal", &["-x"]),
    ("kitty", &[]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("foot", &[]),
    ("xterm", &["-e"]),
];

/// A terminal emulator on this machine and its arguments before a command.
fn terminal() -> Option<(PathBuf, &'static [&'static str])> {
    if let Some(own) = std::env::var_os("TERMINAL").filter(|own| !own.is_empty()).map(PathBuf::from) {
        let own = if own.components().count() > 1 { Some(own) } else { crate::paths::which(&own.to_string_lossy()) };
        if let Some(own) = own {
            let flags = TERMINALS
                .iter()
                .find(|(name, _)| own.file_name().is_some_and(|file| file == *name))
                .map_or(&["-e"][..], |(_, flags)| *flags);
            return Some((own, flags));
        }
    }
    TERMINALS.iter().find_map(|(name, flags)| crate::paths::which(name).map(|path| (path, *flags)))
}

fn open(title: &str, program: &Path, args: &[String]) -> Result<(Script, std::process::Child)> {
    let (terminal, flags) =
        terminal().ok_or(Error::Unsupported("a terminal emulator (x-terminal-emulator, GNOME Terminal, Ptyxis, Konsole, xterm...)"))?;
    let script = Script::write(title, program, args, ".sh")?;
    let launcher = Command::new(&terminal)
        .args(flags)
        .arg("/bin/sh")
        .arg(&script.path)
        .spawn()
        .map_err(|err| Error::Os(format!("couldn't open {}: {err}", terminal.display())))?;
    Ok((script, launcher))
}

pub(super) fn start_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<()> {
    let (script, launcher) = open(title, program, args)?;
    // The script stays until the command ends.
    std::thread::spawn(move || script.wait(launcher));
    Ok(())
}

pub(super) fn run_in_terminal(title: &str, program: &Path, args: &[String]) -> Result<bool> {
    let (script, launcher) = open(title, program, args)?;
    script.wait(launcher)
}
