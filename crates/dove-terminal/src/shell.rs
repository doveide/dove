use std::env;
#[cfg(windows)]
use std::path::PathBuf;

/// The user's default shell and its arguments.
///
/// On Windows: PowerShell 7 (`pwsh`) when installed, then Windows PowerShell,
/// then `%COMSPEC%` (cmd). Elsewhere: `$SHELL`, falling back to `/bin/sh`.
pub fn default_shell() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        if let Some(pwsh) = find_in_path("pwsh.exe") {
            return (pwsh.to_string_lossy().into_owned(), vec!["-NoLogo".into()]);
        }
        if let Some(powershell) = find_in_path("powershell.exe") {
            return (
                powershell.to_string_lossy().into_owned(),
                vec!["-NoLogo".into()],
            );
        }
        let cmd = env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        (cmd, Vec::new())
    }
    #[cfg(not(windows))]
    {
        let shell = env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        (shell, vec!["-l".into()])
    }
}

/// Look `program` up on `PATH`.
#[cfg(windows)]
pub fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}
