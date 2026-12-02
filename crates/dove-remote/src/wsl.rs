//! WSL distros, as `wsl -l -v` lists them, and the paths between Windows
//! and a distro (`\\wsl.localhost\<distro>\home\…` ↔ `/home/…`).

use std::path::{Path, PathBuf};

/// A distro's state column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WslState {
    Running,
    Stopped,
    /// Installing, Converting, Uninstalling, or a localized word.
    Other(String),
}

/// One row of `wsl -l -v`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WslDistro {
    pub name: String,
    pub state: WslState,
    /// WSL version, 1 or 2.
    pub version: u8,
    /// The `*` default distro.
    pub default: bool,
}

/// The installed distros, or none when WSL isn't installed (or fails).
pub fn list_distros() -> Vec<WslDistro> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let mut command = std::process::Command::new("wsl.exe");
    command.args(["-l", "-v"]).env("WSL_UTF8", "1");
    hide_console(&mut command);
    match command.output() {
        Ok(output) if output.status.success() => parse_list(&decode(&output.stdout)),
        Ok(_) => Vec::new(),
        Err(err) => {
            log::debug!("wsl -l -v: {err}");
            Vec::new()
        }
    }
}

/// Keep console programs started from the (windowless) UI from flashing a
/// console window.
pub fn hide_console(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// `wsl.exe` output as text: UTF-16LE (older WSL, or without `WSL_UTF8`),
/// else UTF-8.
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[0xFF, 0xFE])
        || (bytes.len() >= 2 && bytes.len().is_multiple_of(2) && bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() * 2 >= bytes.len() / 2);
    if !utf16 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    let text = String::from_utf16_lossy(&units);
    text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text)
}

/// The rows of `wsl -l -v` output. The header (localized) is the first
/// non-empty line; each row is `[*] NAME STATE VERSION`.
pub fn parse_list(text: &str) -> Vec<WslDistro> {
    text.lines()
        .map(|line| line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\0'))
        .filter(|line| !line.is_empty())
        .skip(1)
        .filter_map(|line| {
            let (default, rest) = match line.strip_prefix('*') {
                Some(rest) => (true, rest.trim_start()),
                None => (false, line),
            };
            let mut words: Vec<&str> = rest.split_whitespace().collect();
            let version = words.pop()?.parse::<u8>().ok()?;
            let state = words.pop()?;
            // Distro names have no spaces; anything left over is the name.
            let name = words.join(" ");
            if name.is_empty() {
                return None;
            }
            let state = match state {
                "Running" => WslState::Running,
                "Stopped" => WslState::Stopped,
                other => WslState::Other(other.to_string()),
            };
            Some(WslDistro { name, state, version, default })
        })
        .collect()
}

/// The Windows path of `linux_path` inside `distro`.
pub fn unc_path(distro: &str, linux_path: &str) -> PathBuf {
    let mut path = format!(r"\\wsl.localhost\{distro}");
    for part in linux_path.split('/').filter(|part| !part.is_empty()) {
        path.push('\\');
        path.push_str(part);
    }
    if !path.ends_with('\\') && linux_path.trim_matches('/').is_empty() {
        path.push('\\');
    }
    PathBuf::from(path)
}

/// The distro and Linux path of a `\\wsl.localhost\…` or `\\wsl$\…` path.
pub fn split_unc(path: &Path) -> Option<(String, String)> {
    let text = path.to_string_lossy().replace('/', "\\");
    let rest = text.strip_prefix(r"\\?\UNC\").map(|rest| format!(r"\\{rest}"));
    let text = rest.as_deref().unwrap_or(&text);
    let lower = text.to_ascii_lowercase();
    let start = [r"\\wsl.localhost\", r"\\wsl$\"].iter().find(|prefix| lower.starts_with(*prefix))?.len();
    let mut parts = text[start..].split('\\').filter(|part| !part.is_empty());
    let distro = parts.next()?.to_string();
    let linux: Vec<&str> = parts.collect();
    Some((distro, format!("/{}", linux.join("/"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    const LIST: &str = "  NAME              STATE           VERSION\r\n\
                        * Ubuntu-24.04      Running         2\r\n  \
                        Debian            Stopped         2\r\n  \
                        docker-desktop    Installing      2\r\n  \
                        legacy            Stopped         1\r\n";

    #[test]
    fn parses_names_states_versions_and_the_default() {
        let distros = parse_list(LIST);
        assert_eq!(distros.len(), 4);
        assert_eq!(
            distros[0],
            WslDistro { name: "Ubuntu-24.04".into(), state: WslState::Running, version: 2, default: true }
        );
        assert_eq!(distros[1].state, WslState::Stopped);
        assert!(!distros[1].default);
        assert_eq!(distros[2].state, WslState::Other("Installing".into()));
        assert_eq!(distros[3].version, 1);
    }

    #[test]
    fn decodes_utf16_output_with_and_without_bom() {
        let bytes = utf16(LIST);
        assert_eq!(parse_list(&decode(&bytes)).len(), 4);
        let mut bom = vec![0xFF, 0xFE];
        bom.extend(utf16(LIST));
        assert_eq!(parse_list(&decode(&bom))[0].name, "Ubuntu-24.04");
        assert_eq!(parse_list(&decode(LIST.as_bytes())).len(), 4);
    }

    #[test]
    fn a_localized_header_and_nul_padding_are_ignored() {
        let text = "  NOM      ÉTAT       VERSION\0\r\n* Ubuntu   Arrêté     2\0\r\n\0";
        let distros = parse_list(text);
        assert_eq!(distros.len(), 1);
        assert_eq!(distros[0].name, "Ubuntu");
        assert_eq!(distros[0].state, WslState::Other("Arrêté".into()));
    }

    #[test]
    fn errors_and_help_text_yield_nothing() {
        assert!(parse_list("Windows Subsystem for Linux has no installed distributions.\r\n").is_empty());
        assert!(parse_list("").is_empty());
    }

    #[test]
    fn unc_paths_roundtrip() {
        let path = unc_path("Ubuntu", "/home/can/kestrel");
        assert_eq!(path, PathBuf::from(r"\\wsl.localhost\Ubuntu\home\can\kestrel"));
        assert_eq!(split_unc(&path), Some(("Ubuntu".into(), "/home/can/kestrel".into())));
        assert_eq!(split_unc(Path::new(r"\\wsl$\Debian")), Some(("Debian".into(), "/".into())));
        assert_eq!(
            split_unc(Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\tmp")),
            Some(("Ubuntu".into(), "/tmp".into()))
        );
        assert_eq!(split_unc(Path::new(r"C:\code")), None);
    }

    #[cfg(windows)]
    #[test]
    fn lists_installed_distros_live() {
        // Whatever is installed must parse without panicking; on this
        // machine `wsl -l -v` lists at least one distro when WSL is present.
        let distros = list_distros();
        for distro in &distros {
            assert!(!distro.name.is_empty());
            assert!(distro.version == 1 || distro.version == 2);
        }
    }
}
