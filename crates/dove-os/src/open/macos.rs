use std::{path::Path, process::Command};

use super::{PackageManager, unix::Script};
use crate::{Error, Result};

pub(super) const PACKAGE_MANAGERS: &[PackageManager] = &[PackageManager::Brew];

/// Terminal opens a `.command` file in a new window and runs it; `open`
/// returns at once.
fn open(title: &str, program: &Path, args: &[String]) -> Result<(Script, std::process::Child)> {
    let script = Script::write(title, program, args, ".command")?;
    let launcher = Command::new("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(&script.path)
        .spawn()
        .map_err(|err| Error::Os(format!("couldn't open Terminal: {err}")))?;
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
