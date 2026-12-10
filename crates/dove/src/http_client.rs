//! GPUI's HTTP client, backed by `ureq` on `smol`'s blocking pool, so GPUI
//! elements such as remote images in Markdown previews (`http://` / `https://`)
//! can fetch over HTTP without blocking the UI thread.

use std::{future::Future, pin::Pin, time::Duration};

use anyhow::{Context as _, bail};
use gpui_kit::http_client::{AsyncBody, HttpClient, Request, Response, Url, http};

/// Maximum response body read into memory (20 MiB).
const MAX_BODY: u64 = 20 * 1024 * 1024;
/// Per-request global timeout.
const TIMEOUT: Duration = Duration::from_secs(15);

pub struct DoveHttpClient {
    agent: ureq::Agent,
    user_agent: http::HeaderValue,
}

impl DoveHttpClient {
    pub fn new() -> Self {
        let agent = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).build().into();
        let user_agent = http::HeaderValue::from_static(concat!("dove/", env!("CARGO_PKG_VERSION")));
        Self { agent, user_agent }
    }
}

impl Default for DoveHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for DoveHttpClient {
    fn send(&self, req: Request<AsyncBody>) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send + 'static>> {
        let agent = self.agent.clone();
        let default_ua = self.user_agent.clone();
        Box::pin(async move {
            let (parts, _body) = req.into_parts();
            let uri = parts.uri.to_string();
            let scheme = parts.uri.scheme_str().unwrap_or_default();
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                bail!("unsupported URL scheme for HTTP client: {uri}");
            }
            let method = parts.method.as_str().to_owned();
            let mut headers: Vec<(String, String)> = Vec::new();
            let mut has_ua = false;
            for (name, value) in &parts.headers {
                if name == http::header::USER_AGENT {
                    has_ua = true;
                }
                if let Ok(text) = value.to_str() {
                    headers.push((name.as_str().to_owned(), text.to_owned()));
                }
            }
            if !has_ua && let Ok(text) = default_ua.to_str() {
                headers.push(("user-agent".to_owned(), text.to_owned()));
            }
            smol::unblock(move || fetch(&agent, &method, &uri, &headers)).await
        })
    }

    fn user_agent(&self) -> Option<&http::HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }
}

fn fetch(agent: &ureq::Agent, method: &str, uri: &str, headers: &[(String, String)]) -> anyhow::Result<Response<AsyncBody>> {
    let mut response = match method {
        "HEAD" => {
            let mut builder = agent.head(uri);
            for (name, value) in headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            builder.call().with_context(|| format!("HEAD {uri}"))?
        }
        _ => {
            let mut builder = agent.get(uri);
            for (name, value) in headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            builder.call().with_context(|| format!("GET {uri}"))?
        }
    };
    let status = http::StatusCode::from_u16(response.status().as_u16()).unwrap_or(http::StatusCode::OK);
    let mut out = Response::builder().status(status);
    for (name, value) in response.headers() {
        if let Ok(value_str) = value.to_str() {
            out = out.header(name.as_str(), value_str);
        }
    }
    let body = if method == "HEAD" {
        Vec::new()
    } else {
        response.body_mut().with_config().limit(MAX_BODY).read_to_vec().with_context(|| format!("reading body from {uri}"))?
    };
    out.body(AsyncBody::from(body)).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
        thread,
    };

    use gpui_kit::http_client::{AsyncBody, HttpClient as _, Request};

    use super::DoveHttpClient;

    #[test]
    fn fetches_http_bytes_and_rejects_non_http_schemes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ =
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\nConnection: close\r\n\r\n\x89PNG");
        });

        let client = DoveHttpClient::new();
        let url = format!("http://{addr}/badge.png");
        let req = Request::get(&url).body(AsyncBody::default()).unwrap();
        let mut response = smol::block_on(client.send(req)).unwrap();
        assert_eq!(response.status(), 200);
        let mut bytes = Vec::new();
        smol::block_on(smol::io::AsyncReadExt::read_to_end(response.body_mut(), &mut bytes)).unwrap();
        assert_eq!(bytes, b"\x89PNG");
        let _ = server.join();

        let bad = Request::get("ftp://example.com/a.png").body(AsyncBody::default()).unwrap();
        assert!(smol::block_on(client.send(bad)).is_err());
    }
}
