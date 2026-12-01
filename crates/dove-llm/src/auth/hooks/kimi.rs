//! Kimi Code: the `kimi-fingerprint` headers hook, sent on the device login,
//! its refresh and every model request.
//!
//! The device id is derived from dove's installation id, so it stays
//! stable (dove-llm never picks a directory of its own).

use std::sync::LazyLock;

use super::Env;
use crate::{
    auth::oauth::OAuthCredentials,
    catalog::spec::ProviderSpec,
    types::{AuthKind, ResolvedAuth},
};

pub const PROVIDER: &str = "kimi-code";
/// `api.kimi.com/coding` admits only approved clients, by `User-Agent`
/// prefix (`KimiCLI/` among them), so the fingerprint is Kimi CLI's: its
/// `KimiCLI/<version>` agent, `X-Msh-Platform: kimi_cli` and the version of
/// its last release, 1.52.0 (`kimi_cli/constant.py` and `auth/oauth.py` of
/// the Apache-2.0 `kimi-cli` package on PyPI).
const CLIENT_VERSION: &str = "1.52.0";

/// Printable ASCII only, trimmed; `fallback` when nothing is left.
fn sanitize(value: &str, fallback: &str) -> String {
    let cleaned: String = value.chars().filter(|ch| (' '..='~').contains(ch)).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() { fallback.to_owned() } else { cleaned.to_owned() }
}

/// node's `os.platform()` label and `os.arch()` name.
fn device_model() -> String {
    let system = match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    };
    format!("{system} {arch}")
}

static HEADERS: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    let device_id = crate::providers::install_id().replace('-', "");
    vec![
        ("User-Agent".to_owned(), format!("KimiCLI/{CLIENT_VERSION}")),
        ("X-Msh-Platform".to_owned(), "kimi_cli".to_owned()),
        ("X-Msh-Version".to_owned(), CLIENT_VERSION.to_owned()),
        ("X-Msh-Device-Name".to_owned(), sanitize(&host, "unknown")),
        ("X-Msh-Device-Model".to_owned(), sanitize(&device_model(), "unknown")),
        ("X-Msh-Os-Version".to_owned(), "unknown".to_owned()),
        ("X-Msh-Device-Id".to_owned(), sanitize(&device_id, "unknown")),
    ]
});

/// The process-stable device headers of every Kimi request
/// (`getKimiCommonHeaders`).
pub fn common_headers() -> Vec<(String, String)> {
    HEADERS.clone()
}

/// The registered `kimi-fingerprint` headers hook.
pub(crate) fn fingerprint(_env: Env<'_>) -> anyhow::Result<Vec<(String, String)>> {
    Ok(common_headers())
}

/// The registered request-auth hook: model requests carry the fingerprint
/// too, with the login's token as the bearer.
pub(crate) fn request_auth(_spec: &ProviderSpec, _credentials: &OAuthCredentials, auth: &mut ResolvedAuth) -> anyhow::Result<()> {
    auth.kind = AuthKind::ApiKey;
    auth.headers.extend(common_headers());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_printable_and_complete() {
        let headers = common_headers();
        assert_eq!(headers, common_headers());
        let get = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
        assert_eq!(get("User-Agent"), Some("KimiCLI/1.52.0"));
        assert_eq!(get("X-Msh-Platform"), Some("kimi_cli"));
        let id = get("X-Msh-Device-Id").unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert!(headers.iter().all(|(_, value)| value.chars().all(|ch| (' '..='~').contains(&ch)) && !value.is_empty()));
        assert_eq!(sanitize(" héllo\u{7}  ", "x"), "hllo");
        assert_eq!(sanitize("\u{1F600}", "fallback"), "fallback");
    }
}
