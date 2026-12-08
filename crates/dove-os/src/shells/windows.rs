use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use super::{Shell, WslDistro};
use crate::paths::which;

pub(super) fn list() -> Vec<Shell> {
    let mut found = Vec::new();
    let no_logo = || vec!["-NoLogo".to_owned()];
    if let Some(pwsh) = which("pwsh") {
        found.push(Shell { name: "PowerShell".into(), program: pwsh, args: no_logo() });
    } else if let Some(powershell) = which("powershell") {
        found.push(Shell { name: "Windows PowerShell".into(), program: powershell, args: no_logo() });
    }
    if let Some(cmd) = which("cmd") {
        found.push(Shell { name: "Command Prompt".into(), program: cmd, args: Vec::new() });
    }
    if let Some(bash) = bash() {
        found.push(Shell { name: "Git Bash".into(), program: bash, args: vec!["--login".into(), "-i".into()] });
    }
    if let Some(wsl) = which("wsl") {
        for distro in wsl_distros() {
            found.push(Shell { name: format!("WSL \u{b7} {}", distro.name), program: wsl.clone(), args: vec!["-d".into(), distro.name] });
        }
    }
    found
}

pub(super) fn default() -> Shell {
    if let Some(pwsh) = which("pwsh") {
        return Shell { name: "PowerShell".into(), program: pwsh, args: vec!["-NoLogo".into()] };
    }
    if let Some(powershell) = which("powershell") {
        return Shell { name: "Windows PowerShell".into(), program: powershell, args: vec!["-NoLogo".into()] };
    }
    let cmd = env::var_os("COMSPEC").filter(|cmd| !cmd.is_empty()).map_or_else(|| PathBuf::from("cmd.exe"), PathBuf::from);
    Shell { name: "Command Prompt".into(), program: cmd, args: Vec::new() }
}

/// Git for Windows' `bin/bash.exe`: next to the `git.exe` on PATH (whose
/// parent, grandparent or great-grandparent is the install root, for the
/// `cmd/`, `bin/` and `mingw64/bin/` layouts), then the usual install roots.
pub(super) fn bash() -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(git) = which("git") {
        roots.extend(git.ancestors().skip(1).take(3).map(Path::to_path_buf));
    }
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(dir) = env::var_os(var) {
            roots.push(Path::new(&dir).join("Git"));
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        roots.push(Path::new(&local).join("Programs").join("Git"));
    }
    roots.into_iter().map(|root| root.join("bin").join("bash.exe")).find(|candidate| candidate.is_file() && !is_system32(candidate))
}

fn is_system32(path: &Path) -> bool {
    path.components().any(|part| {
        let part = part.as_os_str();
        part.eq_ignore_ascii_case("system32") || part.eq_ignore_ascii_case("sysnative")
    })
}

/// Windows PowerShell where it always is, for a `PATH` without it.
pub(super) fn windows_powershell() -> Option<PathBuf> {
    which("powershell").or_else(|| {
        let root = env::var_os("SystemRoot")?;
        let path = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        path.is_file().then_some(path)
    })
}

/// PSReadLine's history in the roaming application data folder.
pub(super) fn powershell_history(_home: &Path) -> Option<PathBuf> {
    crate::paths::config_dir().map(|appdata| appdata.join(r"Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt"))
}

pub(super) fn adopt_login_env() {}

pub(super) fn wsl_home(distro: &str) -> Option<String> {
    let mut command = Command::new("wsl.exe");
    command.args(["-d", distro, "-e", "sh", "-c", "printf %s \"$HOME\""]);
    crate::spawn::quiet(&mut command);
    let output = command.output().ok().filter(|output| output.status.success())?;
    let home = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    home.starts_with('/').then_some(home)
}

pub(super) fn wsl_distros() -> Vec<WslDistro> {
    let mut command = Command::new("wsl.exe");
    command.args(["-l", "-v"]).env("WSL_UTF8", "1");
    crate::spawn::quiet(&mut command);
    match command.output() {
        Ok(output) if output.status.success() => super::parse_wsl_list(&super::decode_wsl(&output.stdout)),
        Ok(_) => Vec::new(),
        Err(err) => {
            log::debug!("wsl -l -v: {err}");
            Vec::new()
        }
    }
}
