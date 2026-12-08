//! The paths between Windows and a WSL distro (`\\wsl.localhost\<distro>\home\…`
//! ↔ `/home/…`). The distros themselves are `dove_os::shells::wsl_distros`.

use std::path::{Path, PathBuf};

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
}
