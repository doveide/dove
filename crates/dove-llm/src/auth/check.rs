//! Check an API key before it is saved: the catalog provider's own probe
//! (`auth::api_key`), or for a custom endpoint, its model list.

use super::api_key::{self, ValidationError, check_provider_key};
use crate::{catalog::spec, http::error_body_detail, types::Json};

/// Check `key` for `provider`. `base_url` is the endpoint the key will be
/// used with: empty (or the catalog's) runs the provider's declared probe;
/// another URL (a self-hosted gateway, a `models.yml` endpoint) lists
/// `{base_url}/models` with it. Blocking. `Ok(Some(n))` when the key works
/// and listed `n` models, `Ok(None)` when it works but nothing was listed,
/// an error saying why otherwise.
pub fn check_key(provider: &str, base_url: &str, key: &str) -> anyhow::Result<Option<usize>> {
    let key = key.trim();
    anyhow::ensure!(!key.is_empty(), "the API key is empty");
    let base = base_url.trim().trim_end_matches('/');
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    if let Some(spec) = spec::provider(provider)
        && (base.is_empty() || catalog_base(spec, base))
    {
        return check_provider_key(spec, key, &env);
    }
    anyhow::ensure!(!base.is_empty(), "no endpoint to check the {provider} key against");
    list_models(&format!("{base}/models"), key)
}

/// Whether a key check failed because the provider refused the key (401,
/// or 403), not for a reason that may pass on its own (no connection, too
/// many requests, an outage).
pub fn key_refused(error: &anyhow::Error) -> bool {
    error.chain().filter_map(|cause| cause.downcast_ref::<ValidationError>()).any(|error| matches!(error.status, Some(401 | 403)))
}

/// Whether `base` is one of the provider's catalog endpoints.
fn catalog_base(spec: &spec::ProviderSpec, base: &str) -> bool {
    let same = |url: &str| url.trim_end_matches('/') == base;
    spec.base_url.as_deref().is_some_and(same) || spec.models.iter().filter_map(|model| model.base_url.as_deref()).any(same)
}

/// The ids of the models an OpenAI-compatible server at `base_url` lists
/// (`{base_url}/models`), asking with `key` unless it is empty (a server
/// that needs none). Blocking.
pub fn server_models(base_url: &str, key: &str) -> anyhow::Result<Vec<String>> {
    let base = base_url.trim().trim_end_matches('/');
    anyhow::ensure!(!base.is_empty(), "no server address");
    let body = models_body(&format!("{base}/models"), key.trim())?;
    Ok(model_ids(&body))
}

fn model_ids(body: &Json) -> Vec<String> {
    let data = body.get("data").and_then(Json::as_array).map(Vec::as_slice).unwrap_or_default();
    data.iter().filter_map(|model| model.get("id").and_then(Json::as_str).map(str::to_owned)).collect()
}

fn list_models(url: &str, key: &str) -> anyhow::Result<Option<usize>> {
    Ok(models_body(url, key)?.get("data").and_then(Json::as_array).map(Vec::len))
}

fn models_body(url: &str, key: &str) -> anyhow::Result<Json> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build()
        .into();
    let mut call = agent.get(url).header("Accept", "application/json");
    if !key.is_empty() {
        for (name, value) in api_key::key_headers(url, key) {
            call = call.header(name.as_str(), value.as_str());
        }
    }
    let mut response = call.call().map_err(|err| anyhow::anyhow!("can't reach {}: {err}", api_key::host_of(url)))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    match status {
        200 => {}
        401 | 403 => return Err(ValidationError { status: Some(status), message: format!("the key was refused ({status})") }.into()),
        _ => {
            let detail = error_body_detail(&text);
            if detail.is_empty() { anyhow::bail!("HTTP {status}") } else { anyhow::bail!("HTTP {status}: {detail}") }
        }
    }
    serde_json::from_str(&text).map_err(|_| anyhow::anyhow!("the model list isn't JSON"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_endpoints_use_the_providers_probe() {
        let anthropic = spec::provider("anthropic-api").unwrap();
        assert!(catalog_base(anthropic, "https://api.anthropic.com"));
        let zai = spec::provider("zai").unwrap();
        assert!(catalog_base(zai, "https://api.z.ai/api/coding/paas/v4"));
        assert!(!catalog_base(zai, "http://gpu-box:8000/v1"));
    }

    /// A server answering one request with `body`; its join gives the
    /// request's lines.
    fn serve_once(body: &'static str) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead as _, BufReader, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = Vec::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line.trim().to_owned());
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            lines
        });
        (base, server)
    }

    #[test]
    fn custom_endpoints_list_their_models() {
        let (base, server) = serve_once(r#"{"data":[{"id":"local"}]}"#);
        assert_eq!(check_key("my-vllm", &base, " sk-local ").unwrap(), Some(1));
        let lines = server.join().unwrap();
        assert!(lines[0].starts_with("GET /v1/models "), "{lines:?}");
        assert!(lines.iter().any(|line| line.eq_ignore_ascii_case("authorization: Bearer sk-local")), "{lines:?}");
        assert!(check_key("unknown-provider", "", "k").is_err());
    }

    #[test]
    fn a_server_without_a_key_names_its_models() {
        let (base, server) = serve_once(r#"{"data":[{"id":"qwen3-coder-30b"},{"id":"deepseek-r1-distill-70b"}]}"#);
        assert_eq!(server_models(&format!("{base}/"), "").unwrap(), ["qwen3-coder-30b", "deepseek-r1-distill-70b"]);
        let lines = server.join().unwrap();
        assert!(!lines.iter().any(|line| line.to_ascii_lowercase().starts_with("authorization")), "no key, no header: {lines:?}");
    }

    /// Only a refused key is refused: a busy or unreachable provider may
    /// take it later.
    #[test]
    fn only_a_refusal_says_the_key_is_refused() {
        use std::io::{BufRead as _, BufReader, Write as _};
        let answering = |status: u16| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}/v1", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 0) && !line.trim().is_empty() {
                    line.clear();
                }
                write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
            });
            (base, server)
        };
        for (status, refused) in [(401, true), (403, true), (429, false), (503, false)] {
            let (base, server) = answering(status);
            let error = check_key("my-vllm", &base, "sk-x").unwrap_err();
            server.join().unwrap();
            assert_eq!(key_refused(&error), refused, "{status}: {error}");
        }
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", gone.local_addr().unwrap());
        drop(gone);
        assert!(!key_refused(&check_key("my-vllm", &base, "sk-x").unwrap_err()), "can't reach it");
    }
}
