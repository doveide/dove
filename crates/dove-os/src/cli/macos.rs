use std::{
    io,
    path::Path,
    process::Command,
};

use super::{Installed, unix};
use crate::{Error, Result};

/// On the PATH macOS sets up (`/etc/paths`).
const DIR: &str = "/usr/local/bin";

pub(super) fn install(name: &str) -> Result<Option<Installed>> {
    let exe = unix::this_program()?;
    let dir = Path::new(DIR);
    let link = dir.join(name);
    if unix::is_already(&link, &exe) {
        return Ok(Some(Installed { on_path: unix::on_path(dir), at: link }));
    }
    unix::refuse_other(&link)?;
    match unix::link(&exe, &link) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            if !link_as_admin(dir, &exe, &link)? {
                return Ok(None);
            }
        }
        Err(err) => return Err(err.into()),
    }
    Ok(Some(Installed { on_path: unix::on_path(dir), at: link }))
}

/// Make `dir` and link `link` to `exe` with an administrator's rights,
/// which macOS asks the password for; `false` when that was cancelled.
fn link_as_admin(dir: &Path, exe: &Path, link: &Path) -> Result<bool> {
    let script = format!("{} with administrator privileges", link_script(dir, exe, link));
    let output = Command::new("/usr/bin/osascript").arg("-e").arg(script).output()?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // -128: the password prompt was cancelled.
    if stderr.contains("(-128)") {
        return Ok(false);
    }
    Err(Error::Os(match stderr.trim() {
        "" => format!("osascript {}", output.status),
        message => message.to_owned(),
    }))
}

/// The AppleScript that makes `dir` and links `link` to `exe` in a shell.
fn link_script(dir: &Path, exe: &Path, link: &Path) -> String {
    format!(
        "do shell script \"mkdir -p \" & quoted form of \"{}\" & \" && ln -sf \" & quoted form of \"{}\" & \" \" & quoted form of \"{}\"",
        applescript_text(&dir.to_string_lossy()),
        applescript_text(&exe.to_string_lossy()),
        applescript_text(&link.to_string_lossy()),
    )
}

/// `text` inside an AppleScript string literal.
fn applescript_text(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The admin fallback's script, run without the password prompt: paths
    /// with spaces, quotes and backslashes reach the shell intact.
    #[test]
    fn the_link_script_quotes_awkward_paths() {
        let root = std::env::temp_dir().join(format!("dove-os-cli-mac-{}", std::process::id()));
        let dir = root.join(r#"it's a "bin" \ dir"#);
        let exe = root.join(r#"dove's "app" \ exe"#);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&exe, "").unwrap();
        let link = dir.join("dove");
        let output = Command::new("/usr/bin/osascript").arg("-e").arg(link_script(&dir, &exe, &link)).output().unwrap();
        let target = std::fs::read_link(&link);
        std::fs::remove_dir_all(&root).unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(target.unwrap(), exe);
    }
}
