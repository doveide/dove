//! Devin: adopt the Devin CLI's seat key (`devin-cli`) or sign in through
//! Windsurf Enterprise (`devin-windsurf`); both store a `devin` API key.
//!
//! The native Devin login (`app.devin.ai/auth/cli/continue`, port 59653)
//! is a plain oauth-code rule.

use std::{
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, bail};

use super::{
    LoginContext,
    support::{Http, REQUEST_TIMEOUT},
};
use crate::auth::{
    LoginOutcome, LoginUi,
    oauth::{CallbackSpec, Pkce, StateMode, form_encode, run_callback_flow},
};

/// Hosts verified to accept the CLI's raw seat key; a CLI bound elsewhere
/// isn't adopted, since the key would go to the default host.
const KNOWN_API_HOSTS: &[&str] = &["server.codeium.com", "server.enterprise.windsurf.com"];
const WINDSURF_AUTHORIZE_URL: &str = "https://windsurf.com/editor/signin";
pub const DEVIN_DEFAULT_BASE_URL: &str = "https://server.codeium.com";
const EXCHANGE_PATH: &str = "/exa.seat_management_pb.SeatManagementService/ExchangePKCEAuthorizationCode";
/// The loopback port the official Devin CLI uses for this flow.
const WINDSURF_CALLBACK_PORT: u16 = 59654;

/// Candidate `credentials.toml` files in probe order: `XDG_DATA_HOME`,
/// `~/.local/share`, then `data_dir`, the system's data folder (`%APPDATA%`,
/// the macOS Library's Application Support); with `system_first` (Windows,
/// where the CLI writes `%APPDATA%`), `data_dir` before the others.
pub fn cli_credential_paths(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    data_dir: Option<PathBuf>,
    system_first: bool,
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if system_first {
        dirs.extend(data_dir.clone());
    }
    if let Some(xdg) = env("XDG_DATA_HOME") {
        dirs.push(xdg.into());
    }
    dirs.push(home.join(".local").join("share"));
    dirs.extend(data_dir);
    let mut files: Vec<PathBuf> = Vec::new();
    for file in dirs.into_iter().filter(|dir| !dir.as_os_str().is_empty()).map(|dir| dir.join("devin").join("credentials.toml")) {
        if !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

/// The seat key from the first candidate that exists; a missing file is
/// skipped, anything else wrong surfaces.
pub fn read_cli_credentials(candidates: &[PathBuf]) -> anyhow::Result<String> {
    for file in candidates {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("Cannot read Devin CLI credentials at {}", file.display())),
        };
        return parse_cli_credentials(&text, file);
    }
    let probed: Vec<String> = candidates.iter().map(|file| file.display().to_string()).collect();
    bail!("No Devin CLI credentials found (probed: {}). Run `devin auth login`, then retry.", probed.join(", "))
}

fn parse_cli_credentials(text: &str, file: &Path) -> anyhow::Result<String> {
    let parsed: toml::Table =
        text.parse().with_context(|| format!("Devin CLI credentials at {} are not valid TOML", file.display()))?;
    let key = parsed.get("windsurf_api_key").and_then(toml::Value::as_str).map(str::trim).unwrap_or_default();
    if key.is_empty() {
        bail!("Devin CLI credentials at {} have no windsurf_api_key. Run `devin auth login`, then retry.", file.display());
    }
    if let Some(server) = parsed.get("api_server_url").and_then(toml::Value::as_str).filter(|url| !url.is_empty()) {
        let host = server.split_once("://").map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(rest));
        if !host.is_some_and(|host| KNOWN_API_HOSTS.contains(&host)) {
            bail!(
                "Devin CLI credentials at {} point at unsupported API server \"{server}\" (supported: {}).",
                file.display(),
                KNOWN_API_HOSTS.join(", ")
            );
        }
    }
    Ok(key.to_owned())
}

/// `login "custom" hook="devin-cli"`: never prompts, never goes online.
pub(crate) fn login_cli(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    let home = dove_home::home_dir().context("no home folder")?;
    let env = |name: &str| (cx.env)(name).filter(|value| !value.is_empty());
    read_cli_credentials(&cli_credential_paths(&home, &env, dove_os::paths::data_dir(), cfg!(windows))).map(LoginOutcome::ApiKey)
}

/// `login "custom" hook="devin-windsurf"`: Windsurf Enterprise seats can't
/// finish Devin's own flow, so this drives the Windsurf editor sign-in
/// (PKCE, `127.0.0.1:59654`) and trades the code for the seat's raw key.
pub(crate) fn login_windsurf(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    windsurf_with(cx.ui, WINDSURF_CALLBACK_PORT, WINDSURF_AUTHORIZE_URL, DEVIN_DEFAULT_BASE_URL)
}

pub(crate) fn windsurf_with(ui: &dyn LoginUi, port: u16, authorize: &str, server: &str) -> anyhow::Result<LoginOutcome> {
    let pkce = Pkce::new();
    let callback = CallbackSpec { hostname: "127.0.0.1".to_owned(), ..CallbackSpec::loopback(port, "/callback") };
    let key = run_callback_flow(
        &callback,
        StateMode::Uuid,
        ui,
        |state, redirect_uri| {
            let query = form_encode([
                ("response_type", "code"),
                ("redirect_uri", redirect_uri),
                ("state", state),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("prompt", "login"),
                ("redirect_parameters_type", "query"),
            ]);
            Ok((
                format!("{authorize}?{query}"),
                "Sign in with your Windsurf (Enterprise) account in your browser. If it can't reach this machine, paste the final redirect URL here.".to_owned(),
            ))
        },
        |code, _state, _redirect| exchange_windsurf_code(server, code, &pkce.verifier),
    )?;
    Ok(LoginOutcome::ApiKey(key))
}

fn put_string(out: &mut Vec<u8>, field: u32, value: &str) {
    put_varint(out, u64::from(field << 3 | 2));
    put_varint(out, value.len() as u64);
    out.extend_from_slice(value.as_bytes());
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Field 1 (`apiKey`) of `ExchangePKCEAuthorizationCodeResponse`; `None`
/// for anything that isn't a well-formed message.
fn decode_api_key(bytes: &[u8]) -> Option<String> {
    let mut at = 0;
    let mut key = None;
    while at < bytes.len() {
        let tag = varint(bytes, &mut at)?;
        match tag & 7 {
            0 => {
                varint(bytes, &mut at)?;
            }
            1 => at = at.checked_add(8).filter(|end| *end <= bytes.len())?,
            2 => {
                let len = usize::try_from(varint(bytes, &mut at)?).ok()?;
                let end = at.checked_add(len).filter(|end| *end <= bytes.len())?;
                if tag >> 3 == 1 {
                    key = Some(String::from_utf8(bytes[at..end].to_vec()).ok()?);
                }
                at = end;
            }
            5 => at = at.checked_add(4).filter(|end| *end <= bytes.len())?,
            _ => return None,
        }
    }
    Some(key.unwrap_or_default())
}

/// The message, else its gunzipped self.
fn decode_unary(bytes: &[u8]) -> Option<String> {
    decode_api_key(bytes).or_else(|| {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(bytes).read_to_end(&mut plain).ok()?;
        decode_api_key(&plain)
    })
}

/// The Connect unary exchange: a protobuf `{authorizationCode, codeVerifier}`
/// for the seat's key. The answer's `gsk-…` wire form loses its `g`.
pub(crate) fn exchange_windsurf_code(server: &str, code: &str, verifier: &str) -> anyhow::Result<String> {
    let mut body = Vec::new();
    put_string(&mut body, 1, code);
    put_string(&mut body, 2, verifier);
    // Any other content type is answered 200 with an empty body.
    let response = Http::new(REQUEST_TIMEOUT).post(
        &format!("{server}{EXCHANGE_PATH}"),
        &[("connect-protocol-version", "1"), ("accept", "*/*")],
        "application/proto",
        body,
    )?;
    if !response.ok() {
        bail!("Windsurf code exchange failed: {} {}", response.status, response.text());
    }
    let key = decode_unary(&response.body).filter(|key| !key.is_empty()).context("Windsurf code exchange returned no API key")?;
    Ok(key.strip_prefix('g').filter(|_| key.starts_with("gsk-")).map_or(key.clone(), str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::{super::support::test_support::*, *};

    #[test]
    fn credential_paths_follow_the_cli() {
        let home = Path::new("/home/u");
        let env = |name: &str| match name {
            "XDG_DATA_HOME" => Some("/home/u/.local/share".to_owned()),
            _ => None,
        };
        let windows = cli_credential_paths(home, &env, Some(PathBuf::from("C:/Users/u/AppData/Roaming")), true);
        assert_eq!(windows[0], Path::new("C:/Users/u/AppData/Roaming/devin/credentials.toml"), "%APPDATA% first");
        assert_eq!(windows.len(), 2, "XDG equals ~/.local/share: listed once");
        let macos = cli_credential_paths(home, &env, Some(home.join("Library").join("Application Support")), false);
        assert_eq!(macos.last().unwrap(), &home.join("Library").join("Application Support").join("devin").join("credentials.toml"));
        let linux = cli_credential_paths(home, &env, Some(home.join(".local").join("share")), false);
        assert_eq!(linux.len(), 1);
    }

    #[test]
    fn adopts_the_cli_seat_key() {
        let dir = std::env::temp_dir().join(format!("dove-devin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.toml");
        let good = dir.join("good.toml");
        std::fs::write(&good, "windsurf_api_key = \" sk-ws-abc \"\napi_server_url = \"https://server.codeium.com\"\n").unwrap();
        assert_eq!(read_cli_credentials(&[missing.clone(), good.clone()]).unwrap(), "sk-ws-abc");

        let elsewhere = dir.join("elsewhere.toml");
        std::fs::write(&elsewhere, "windsurf_api_key = \"k\"\napi_server_url = \"https://evil.example\"\n").unwrap();
        assert!(read_cli_credentials(&[elsewhere]).unwrap_err().to_string().contains("unsupported API server"));
        let empty = dir.join("empty.toml");
        std::fs::write(&empty, "other = 1\n").unwrap();
        assert!(read_cli_credentials(&[empty]).unwrap_err().to_string().contains("no windsurf_api_key"));
        assert!(read_cli_credentials(&[missing]).unwrap_err().to_string().starts_with("No Devin CLI credentials found"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn protobuf_round_trip() {
        let mut message = Vec::new();
        put_string(&mut message, 2, "name");
        put_string(&mut message, 1, "gsk-ws-key");
        put_varint(&mut message, 7 << 3);
        put_varint(&mut message, 300);
        assert_eq!(decode_api_key(&message).as_deref(), Some("gsk-ws-key"));
        assert_eq!(decode_api_key(&[0x0a, 0x05, b'a']), None);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &message).unwrap();
        assert_eq!(decode_unary(&gz.finish().unwrap()).as_deref(), Some("gsk-ws-key"));
    }

    #[test]
    fn windsurf_login_exchanges_the_code_for_the_seat_key() {
        let (server, seen) = serve(|request| {
            assert_eq!(request.path, EXCHANGE_PATH);
            assert_eq!(request.header("content-type"), Some("application/proto"));
            assert_eq!(request.header("connect-protocol-version"), Some("1"));
            let mut reply = Vec::new();
            put_string(&mut reply, 1, "gsk-ws-seat");
            put_string(&mut reply, 3, "https://server.codeium.com");
            Reply { status: 200, headers: vec![("content-type".into(), "application/proto".into())], body: reply }
        });
        let mut ui = ScriptUi::default();
        ui.paste_waits = true;
        ui.on_open = Some(Box::new(|url: &str| {
            let query = crate::auth::oauth::parse_query(url.split_once('?').unwrap().1);
            let get = |key: &str| query.iter().find(|(name, _)| name == key).unwrap().1.clone();
            assert_eq!(get("prompt"), "login");
            assert_eq!(get("redirect_parameters_type"), "query");
            let state = get("state");
            assert_eq!(state.len(), 36, "a UUID state");
            let redirect = get("redirect_uri");
            assert!(redirect.starts_with("http://127.0.0.1:"));
            std::thread::spawn(move || {
                let _ = ureq::get(&format!("{redirect}?code=ws-code&state={state}")).call();
            });
        }));
        let outcome = windsurf_with(&ui, 0, "https://windsurf.example/editor/signin", &server).unwrap();
        assert_eq!(outcome, LoginOutcome::ApiKey("sk-ws-seat".into()));
        let request = seen.lock().unwrap()[0].clone();
        let mut at = 0;
        assert_eq!(varint(&request.body, &mut at), Some(1 << 3 | 2));
        let len = varint(&request.body, &mut at).unwrap() as usize;
        assert_eq!(&request.body[at..at + len], b"ws-code");
    }
}
