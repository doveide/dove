//! `cline-pass-client`: the client-identity headers of the official Cline
//! CLI, which Cline's gateway uses to gate some roster entries to Cline
//! clients.

use super::Env;

/// The CLI's client headers, without a task id.
pub(super) fn client_headers(_env: Env<'_>) -> anyhow::Result<Vec<(String, String)>> {
    Ok([
        ("HTTP-Referer", "https://cline.bot"),
        ("X-Title", "Cline"),
        ("X-IS-MULTIROOT", "false"),
        ("X-CLIENT-TYPE", "cline-sdk"),
        ("User-Agent", "Cline/3.0.58"),
        ("X-CLIENT-VERSION", "3.0.58"),
        ("X-PLATFORM", platform()),
        ("X-PLATFORM-VERSION", "3.0.54"),
        ("X-CORE-VERSION", "0.0.79"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect())
}

/// Node's `process.platform` for this OS.
fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_identify_a_cline_client() {
        let headers = client_headers(&|_| None).unwrap();
        assert!(headers.contains(&("X-CLIENT-TYPE".to_owned(), "cline-sdk".to_owned())));
        let platform = headers.iter().find(|(name, _)| name == "X-PLATFORM").map(|(_, value)| value.as_str());
        assert!(matches!(platform, Some("win32" | "darwin" | "linux")));
    }
}
