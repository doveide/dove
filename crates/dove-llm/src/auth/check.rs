//! Check an API key before it is saved: the catalog provider's own probe
//! (`auth::api_key`), or for a custom endpoint, its model list.

use super::api_key::{self, check_provider_key};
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

/// Whether `base` is one of the provider's catalog endpoints.
fn catalog_base(spec: &spec::ProviderSpec, base: &str) -> bool {
    let same = |url: &str| url.trim_end_matches('/') == base;
    spec.base_url.as_deref().is_some_and(same) || spec.models.iter().filter_map(|model| model.base_url.as_deref()).any(same)
}

fn list_models(url: &str, key: &str) -> anyhow::Result<Option<usize>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .build()
        .into();
    let mut call = agent.get(url).header("Accept", "application/json");
    for (name, value) in api_key::key_headers(url, key) {
        call = call.header(name.as_str(), value.as_str());
    }
    let mut response = call.call().map_err(|err| anyhow::anyhow!("can't reach {}: {err}", api_key::host_of(url)))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    match status {
        200 => {}
        401 | 403 => anyhow::bail!("the key was refused ({status})"),
        _ => {
            let detail = error_body_detail(&text);
            if detail.is_empty() { anyhow::bail!("HTTP {status}") } else { anyhow::bail!("HTTP {status}: {detail}") }
        }
    }
    let body: Json = serde_json::from_str(&text).map_err(|_| anyhow::anyhow!("the model list isn't JSON"))?;
    Ok(body.get("data").and_then(Json::as_array).map(Vec::len))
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

    #[test]
    fn custom_endpoints_list_their_models() {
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
            let body = r#"{"data":[{"id":"local"}]}"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            lines
        });
        assert_eq!(check_key("my-vllm", &base, " sk-local ").unwrap(), Some(1));
        let lines = server.join().unwrap();
        assert!(lines[0].starts_with("GET /v1/models "), "{lines:?}");
        assert!(lines.iter().any(|line| line.eq_ignore_ascii_case("authorization: Bearer sk-local")), "{lines:?}");
        assert!(check_key("unknown-provider", "", "k").is_err());
    }
}
