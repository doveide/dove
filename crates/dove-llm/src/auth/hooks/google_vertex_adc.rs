//! Vertex AI credentials (`google-vertex-adc`): `GOOGLE_CLOUD_API_KEY`, or
//! Application Default Credentials with a project and a location.
//!
//! ADC is the file `GOOGLE_APPLICATION_CREDENTIALS` names, else gcloud's
//! `application_default_credentials.json` (`%APPDATA%\gcloud\` on Windows,
//! `~/.config/gcloud/` elsewhere), else the GCE metadata server. The file
//! may hold an `authorized_user` (refresh-token grant), a `service_account`
//! (an RS256 JWT bearer grant), an `external_account_authorized_user`
//! (workforce refresh at its `token_url`) or an
//! `impersonated_service_account` (a source token traded at IAM
//! Credentials). Tokens are cached per source and renewed 60 s before
//! they expire.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, bail};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};

use super::{Env, time::rfc3339_ms};
use crate::{
    auth::oauth::{form_encode, now_ms},
    catalog::spec::ProviderSpec,
    types::{AuthKind, ResolvedAuth},
};

const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const METADATA_TOKEN_URL: &str = "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token";
const IAM_CREDENTIALS_URL: &str = "https://iamcredentials.googleapis.com/v1";
const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const METADATA_TIMEOUT: Duration = Duration::from_secs(2);
const REFRESH_SKEW_MS: i64 = 60_000;
/// Vertex's API version with long decodes (`continuationToken`).
pub const API_VERSION: &str = "v1beta1";

/// The `google-vertex-adc` env hook: `GOOGLE_CLOUD_API_KEY` as a key (on
/// the ambient location's host, else the global one); or, with ADC, a
/// project and a location, a keyless credential whose `base_url` is that
/// project's location (`…/v1beta1/projects/<p>/locations/<l>`) and whose
/// bearer token the Vertex wire takes from [`access_token`].
pub(crate) fn env_auth(_spec: &ProviderSpec, var: Env<'_>) -> Option<ResolvedAuth> {
    if let Some(key) = var("GOOGLE_CLOUD_API_KEY") {
        let location = location(var).unwrap_or_else(|| "global".to_owned());
        let base_url = format!("https://{}/{API_VERSION}", endpoint_host(&location));
        return Some(ResolvedAuth { kind: AuthKind::ApiKey, token: key, base_url: Some(base_url), ..Default::default() });
    }
    let file = var("GOOGLE_APPLICATION_CREDENTIALS").map(PathBuf::from).or_else(user_adc_path)?;
    let (project, location) = (project(var)?, location(var)?);
    file.exists().then(|| ResolvedAuth {
        kind: AuthKind::None,
        base_url: Some(format!("https://{}/{API_VERSION}/projects/{project}/locations/{location}", endpoint_host(&location))),
        project_id: Some(project),
        ..Default::default()
    })
}

/// The Vertex AI host serving `location`.
pub fn endpoint_host(location: &str) -> String {
    match location {
        "global" => "aiplatform.googleapis.com".to_owned(),
        "eu" | "us" => format!("aiplatform.{location}.rep.googleapis.com"),
        other => format!("{other}-aiplatform.googleapis.com"),
    }
}

/// `GOOGLE_CLOUD_PROJECT`, `GCP_PROJECT` or `GCLOUD_PROJECT`.
pub fn project(var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    ["GOOGLE_CLOUD_PROJECT", "GCP_PROJECT", "GCLOUD_PROJECT"].into_iter().find_map(var)
}

/// `GOOGLE_VERTEX_LOCATION`, `GOOGLE_CLOUD_LOCATION` or `VERTEX_LOCATION`.
pub fn location(var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    ["GOOGLE_VERTEX_LOCATION", "GOOGLE_CLOUD_LOCATION", "VERTEX_LOCATION"].into_iter().find_map(var)
}

/// gcloud's user ADC file (`%APPDATA%\gcloud`, `~/.config/gcloud`).
pub fn user_adc_path() -> Option<PathBuf> {
    Some(dove_os::paths::tools_config_dir()?.join("gcloud").join("application_default_credentials.json"))
}

/// Where the token exchanges go; tests point them at a fake.
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    pub token_url: String,
    pub metadata_url: String,
    pub iam_url: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self { token_url: OAUTH_TOKEN_URL.to_owned(), metadata_url: METADATA_TOKEN_URL.to_owned(), iam_url: IAM_CREDENTIALS_URL.to_owned() }
    }
}

struct Cached {
    token: String,
    expires_at_ms: i64,
}

static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(Mutex::default);
/// The newest workforce refresh token per file token: STS may rotate it,
/// and the file is never rewritten.
static ROTATED: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

/// A bearer token for Vertex AI from ADC (cached until a minute before it
/// expires).
pub fn access_token() -> anyhow::Result<String> {
    access_token_with(&Endpoints::default(), &|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

pub(crate) fn access_token_with(endpoints: &Endpoints, var: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<String> {
    let file = adc_file(var)?;
    let source = match &file {
        Some((path, _)) => path.display().to_string(),
        None => "metadata".to_owned(),
    };
    if let Some(cached) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&source)
        && cached.expires_at_ms - REFRESH_SKEW_MS > now_ms()
    {
        return Ok(cached.token.clone());
    }
    let token = match &file {
        Some((_, credentials)) => exchange(endpoints, credentials)?,
        None => metadata_token(endpoints).ok_or_else(|| {
            anyhow::anyhow!(
                "Vertex AI requires Application Default Credentials. Set GOOGLE_APPLICATION_CREDENTIALS, run `gcloud auth application-default login`, or run on a GCE/Cloud Run instance with a service account."
            )
        })?,
    };
    let access = token["access_token"].as_str().filter(|token| !token.is_empty()).context("Google returned no access token")?.to_owned();
    let expires_in = token["expires_in"].as_i64().unwrap_or(3600);
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(source, Cached { token: access.clone(), expires_at_ms: now_ms() + expires_in * 1000 });
    Ok(access)
}

/// The ADC file and its JSON; `None` when there is none (the metadata
/// server is next). A missing `GOOGLE_APPLICATION_CREDENTIALS` file is an
/// error.
fn adc_file(var: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Option<(PathBuf, Value)>> {
    if let Some(path) = var("GOOGLE_APPLICATION_CREDENTIALS").map(PathBuf::from) {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("GOOGLE_APPLICATION_CREDENTIALS points to a missing file: {}", path.display()))?;
        return Ok(Some((path, serde_json::from_str(&text).context("reading GOOGLE_APPLICATION_CREDENTIALS")?)));
    }
    let Some(path) = user_adc_path() else { return Ok(None) };
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some((path, serde_json::from_str(&text).context("reading gcloud's application default credentials")?))),
        Err(_) => Ok(None),
    }
}

fn exchange(endpoints: &Endpoints, credentials: &Value) -> anyhow::Result<Value> {
    let kind = credentials["type"].as_str().unwrap_or_default();
    match kind {
        "service_account" => jwt_grant(endpoints, credentials),
        "authorized_user" => refresh_grant(endpoints, credentials),
        "external_account_authorized_user" => workforce_grant(credentials),
        "impersonated_service_account" => {
            let url = credentials["service_account_impersonation_url"].as_str().unwrap_or_default();
            let target = url
                .rsplit('/')
                .next()
                .and_then(|last| last.split_once(':'))
                .filter(|(_, method)| *method == "generateAccessToken" || *method == "generateIdToken")
                .map(|(target, _)| target.to_owned())
                .with_context(|| format!("Cannot extract target principal from {url}"))?;
            let source = &credentials["source_credentials"];
            let source_token = match source["type"].as_str() {
                Some("service_account") => jwt_grant(endpoints, source)?,
                Some("authorized_user") => refresh_grant(endpoints, source)?,
                other => bail!("Unsupported ADC credential type: {}", other.unwrap_or("none")),
            };
            let bearer = source_token["access_token"].as_str().unwrap_or_default();
            let body = json!({ "delegates": credentials["delegates"].as_array().cloned().unwrap_or_default(), "scope": [CLOUD_PLATFORM_SCOPE], "lifetime": "3600s" });
            let reply = post(
                &format!("{}/projects/-/serviceAccounts/{target}:generateAccessToken", endpoints.iam_url.trim_end_matches('/')),
                "application/json",
                &body.to_string(),
                &[("Authorization", format!("Bearer {bearer}"))],
            )
            .context("Google Impersonation token exchange failed")?;
            let expires_in = reply["expireTime"].as_str().and_then(rfc3339_ms).map_or(3600, |at| ((at - now_ms()) / 1000).max(0));
            Ok(json!({ "access_token": reply["accessToken"], "expires_in": expires_in }))
        }
        other => bail!("Unsupported ADC credential type: {other}"),
    }
}

fn refresh_grant(endpoints: &Endpoints, credentials: &Value) -> anyhow::Result<Value> {
    let field = |key: &str| credentials[key].as_str().unwrap_or_default();
    let body = form_encode([
        ("client_id", field("client_id")),
        ("client_secret", field("client_secret")),
        ("refresh_token", field("refresh_token")),
        ("grant_type", "refresh_token"),
    ]);
    post(&endpoints.token_url, "application/x-www-form-urlencoded", &body, &[]).context("Google OAuth token exchange failed")
}

fn workforce_grant(credentials: &Value) -> anyhow::Result<Value> {
    let field = |key: &str| credentials[key].as_str().unwrap_or_default();
    let stored = field("refresh_token").to_owned();
    let refresh = ROTATED.lock().unwrap_or_else(PoisonError::into_inner).get(&stored).cloned().unwrap_or_else(|| stored.clone());
    let body = form_encode([("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())]);
    let basic = STANDARD.encode(format!("{}:{}", field("client_id"), field("client_secret")));
    let token = post(field("token_url"), "application/x-www-form-urlencoded", &body, &[("Authorization", format!("Basic {basic}"))])
        .context("Google OAuth token exchange failed")?;
    if let Some(rotated) = token["refresh_token"].as_str().filter(|token| !token.is_empty()) {
        ROTATED.lock().unwrap_or_else(PoisonError::into_inner).insert(stored, rotated.to_owned());
    }
    Ok(token)
}

fn jwt_grant(endpoints: &Endpoints, credentials: &Value) -> anyhow::Result<Value> {
    let now = now_ms() / 1000;
    let claims = json!({
        "iss": credentials["client_email"],
        "scope": CLOUD_PLATFORM_SCOPE,
        "aud": OAUTH_TOKEN_URL,
        "exp": now + 3600,
        "iat": now,
    });
    let assertion =
        sign_jwt_rs256(&claims, credentials["private_key"].as_str().unwrap_or_default(), credentials["private_key_id"].as_str())?;
    let body = form_encode([("grant_type", JWT_BEARER_GRANT), ("assertion", assertion.as_str())]);
    post(&endpoints.token_url, "application/x-www-form-urlencoded", &body, &[]).context("Google OAuth token exchange failed")
}

/// `header.claims.signature`, RS256 with the PKCS#8 PEM key.
pub(crate) fn sign_jwt_rs256(claims: &Value, private_key_pem: &str, key_id: Option<&str>) -> anyhow::Result<String> {
    let mut header = json!({ "alg": "RS256", "typ": "JWT" });
    if let Some(key_id) = key_id {
        header["kid"] = json!(key_id);
    }
    let payload = format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let body: String = private_key_pem.lines().filter(|line| !line.starts_with("-----")).flat_map(|line| line.trim().chars()).collect();
    anyhow::ensure!(!body.is_empty(), "Invalid PEM: empty body");
    let der = STANDARD.decode(body).context("Invalid PEM")?;
    let key = ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|error| anyhow::anyhow!("invalid service-account key: {error}"))?;
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), payload.as_bytes(), &mut signature)
        .map_err(|_| anyhow::anyhow!("signing the service-account JWT failed"))?;
    Ok(format!("{payload}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// The GCE metadata server's token, if it answers within 2 s.
fn metadata_token(endpoints: &Endpoints) -> Option<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(METADATA_TIMEOUT)).build().into();
    let mut response = agent.get(&endpoints.metadata_url).header("Metadata-Flavor", "Google").call().ok()?;
    serde_json::from_str(&response.body_mut().read_to_string().ok()?).ok()
}

fn post(url: &str, content_type: &str, body: &str, headers: &[(&str, String)]) -> anyhow::Result<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(REQUEST_TIMEOUT)).http_status_as_error(false).build().into();
    let mut request = agent.post(url).header("Content-Type", content_type);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let mut response = request.send(body).with_context(|| format!("requesting {url}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        bail!("({status}): {}", text.trim().chars().take(500).collect::<String>());
    }
    serde_json::from_str(&text).context("the token endpoint did not answer JSON")
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::Arc,
        thread,
    };

    use super::*;
    use crate::auth::oauth::parse_query;

    const TEST_KEY: &str = include_str!("fixtures/test-service-account.pem");

    type Log = Arc<Mutex<Vec<(String, String, String)>>>;

    /// A fake token endpoint: `(path, authorization, body)` per request.
    fn server(handler: impl Fn(&str, &str) -> (u16, String) + Send + 'static) -> (String, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log: Log = Arc::default();
        let seen = Arc::clone(&log);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let (mut length, mut authorization) = (0usize, String::new());
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                        if name.eq_ignore_ascii_case("authorization") {
                            authorization = value.trim().to_owned();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let (status, reply) = handler(&path, &body);
                seen.lock().unwrap().push((path, authorization, body));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (base, log)
    }

    fn endpoints(base: &str) -> Endpoints {
        Endpoints { token_url: format!("{base}/token"), metadata_url: format!("{base}/metadata"), iam_url: format!("{base}/iam") }
    }

    fn adc_file(name: &str, value: &Value) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("dove-adc-{name}-{}-{nanos}.json", std::process::id()));
        std::fs::write(&path, value.to_string()).unwrap();
        path
    }

    #[test]
    fn env_hook_needs_a_key_or_adc_with_project_and_location() {
        let spec = crate::catalog::spec::provider("google-vertex").unwrap();
        assert_eq!(spec.env_hook.as_deref(), Some("google-vertex-adc"));
        assert!(super::super::env("google-vertex-adc").is_some(), "registered");
        let file = adc_file("env", &json!({ "type": "authorized_user" }));
        let path = file.display().to_string();
        let vars =
            |pairs: Vec<(&'static str, String)>| move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, v)| v.clone());
        let key = env_auth(spec, &vars(vec![("GOOGLE_CLOUD_API_KEY", "AIza-k".into())])).unwrap();
        assert_eq!((key.kind, key.token.as_str()), (AuthKind::ApiKey, "AIza-k"));
        assert_eq!(key.base_url.as_deref(), Some("https://aiplatform.googleapis.com/v1beta1"));
        let adc_only = vars(vec![("GOOGLE_APPLICATION_CREDENTIALS", path.clone())]);
        assert_eq!(env_auth(spec, &adc_only), None, "no project/location");
        let full = vars(vec![
            ("GOOGLE_APPLICATION_CREDENTIALS", path.clone()),
            ("GCP_PROJECT", "p".into()),
            ("VERTEX_LOCATION", "us-central1".into()),
        ]);
        let adc = env_auth(spec, &full).unwrap();
        assert_eq!((adc.kind, adc.project_id.as_deref()), (AuthKind::None, Some("p")));
        assert_eq!(adc.base_url.as_deref(), Some("https://us-central1-aiplatform.googleapis.com/v1beta1/projects/p/locations/us-central1"));
        let missing = vars(vec![
            ("GOOGLE_APPLICATION_CREDENTIALS", format!("{path}.missing")),
            ("GCP_PROJECT", "p".into()),
            ("VERTEX_LOCATION", "us-central1".into()),
        ]);
        assert_eq!(env_auth(spec, &missing), None);
        assert_eq!(endpoint_host("eu"), "aiplatform.eu.rep.googleapis.com");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn authorized_user_refresh_is_cached() {
        let (base, log) = server(|path, body| {
            let form = parse_query(body);
            let ok = path == "/token"
                && form.iter().any(|(k, v)| k == "refresh_token" && v == "1//user")
                && form.iter().any(|(k, v)| k == "client_secret" && v == "s");
            if ok { (200, json!({ "access_token": "ya29.user", "expires_in": 3600 }).to_string()) } else { (400, "{}".into()) }
        });
        let file =
            adc_file("user", &json!({ "type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "1//user" }));
        let path = file.display().to_string();
        let var = move |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| path.clone());
        assert_eq!(access_token_with(&endpoints(&base), &var).unwrap(), "ya29.user");
        assert_eq!(access_token_with(&endpoints(&base), &var).unwrap(), "ya29.user");
        assert_eq!(log.lock().unwrap().len(), 1, "the second call is served from the cache");
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn service_account_signs_an_rs256_assertion() {
        let (base, log) = server(|_, body| {
            let form = parse_query(body);
            let grant = form.iter().find(|(k, _)| k == "grant_type").map(|(_, v)| v.as_str());
            if grant == Some(JWT_BEARER_GRANT) {
                (200, json!({ "access_token": "ya29.sa", "expires_in": 3600 }).to_string())
            } else {
                (400, "{}".into())
            }
        });
        let file = adc_file(
            "sa",
            &json!({ "type": "service_account", "client_email": "bot@p.iam.gserviceaccount.com", "private_key": TEST_KEY, "private_key_id": "kid-1" }),
        );
        let path = file.display().to_string();
        let var = move |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| path.clone());
        assert_eq!(access_token_with(&endpoints(&base), &var).unwrap(), "ya29.sa");
        let body = log.lock().unwrap()[0].2.clone();
        let assertion = parse_query(&body).into_iter().find(|(k, _)| k == "assertion").unwrap().1;
        let parts: Vec<&str> = assertion.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header, json!({ "alg": "RS256", "typ": "JWT", "kid": "kid-1" }));
        let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!((claims["iss"].as_str(), claims["aud"].as_str()), (Some("bot@p.iam.gserviceaccount.com"), Some(OAUTH_TOKEN_URL)));
        // The signature verifies with the key's public half.
        let der = STANDARD.decode(TEST_KEY.lines().filter(|l| !l.starts_with("-----")).collect::<String>()).unwrap();
        let key = ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap();
        let public = ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, key.public().as_ref());
        public.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn impersonation_and_workforce_and_errors() {
        let (base, log) = server(|path, _| match path {
            "/token" => (200, json!({ "access_token": "source-token", "expires_in": 3600, "refresh_token": "rotated" }).to_string()),
            "/iam/projects/-/serviceAccounts/target@p.iam.gserviceaccount.com:generateAccessToken" => {
                (200, json!({ "accessToken": "impersonated", "expireTime": "2099-01-01T00:00:00Z" }).to_string())
            }
            _ => (404, "{}".into()),
        });
        let file = adc_file(
            "imp",
            &json!({
                "type": "impersonated_service_account",
                "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/target@p.iam.gserviceaccount.com:generateAccessToken",
                "source_credentials": { "type": "authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "r" }
            }),
        );
        let path = file.display().to_string();
        let var = move |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| path.clone());
        assert_eq!(access_token_with(&endpoints(&base), &var).unwrap(), "impersonated");
        let iam = log.lock().unwrap()[1].clone();
        assert_eq!(iam.1, "Bearer source-token");
        assert_eq!(serde_json::from_str::<Value>(&iam.2).unwrap()["lifetime"], "3600s");
        let _ = std::fs::remove_file(file);

        let workforce = adc_file(
            "wf",
            &json!({ "type": "external_account_authorized_user", "client_id": "c", "client_secret": "s", "refresh_token": "wf-1", "token_url": format!("{base}/token") }),
        );
        let path = workforce.display().to_string();
        let var = move |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| path.clone());
        assert_eq!(access_token_with(&endpoints(&base), &var).unwrap(), "source-token");
        let request = log.lock().unwrap().last().cloned().unwrap();
        assert_eq!(request.1, format!("Basic {}", STANDARD.encode("c:s")));
        assert_eq!(ROTATED.lock().unwrap().get("wf-1").map(String::as_str), Some("rotated"));
        let _ = std::fs::remove_file(workforce);

        let missing = |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| "Z:/nope/adc.json".to_owned());
        assert!(access_token_with(&endpoints(&base), &missing).unwrap_err().to_string().contains("missing file"));
        let odd = adc_file("odd", &json!({ "type": "gdch_service_account" }));
        let path = odd.display().to_string();
        let var = move |name: &str| (name == "GOOGLE_APPLICATION_CREDENTIALS").then(|| path.clone());
        assert!(access_token_with(&endpoints(&base), &var).unwrap_err().to_string().contains("Unsupported ADC credential type"));
        let _ = std::fs::remove_file(odd);
    }
}
