//! `web` fetch's HTTP side: a GET per redirect hop, each hop's address
//! checked (only http and https; no loopback, private, link-local or other
//! local-network address unless the call allows it), the body capped.

use std::{
    io::Read,
    net::{IpAddr, Ipv4Addr, ToSocketAddrs},
    sync::LazyLock,
    time::Duration,
};

use dove_llm::AbortSignal;
use url::{Host, Url};

/// Redirects followed before giving up.
const MAX_REDIRECTS: usize = 10;
/// The most of a body downloaded.
pub const MAX_BODY: usize = 5 * 1024 * 1024;
/// One request, connect to last byte.
pub const TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = concat!("Mozilla/5.0 (compatible; dove-flock/", env!("CARGO_PKG_VERSION"), "; web fetch)");
const ACCEPT: &str = "text/html,application/xhtml+xml,application/json;q=0.9,text/plain;q=0.8,*/*;q=0.5";

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .timeout_connect(Some(Duration::from_secs(10)))
        .build()
        .into()
});

pub struct Fetched {
    /// Where the last hop landed.
    pub url: Url,
    pub status: u16,
    /// Lowercase, without parameters (`text/html`).
    pub content_type: String,
    pub body: Vec<u8>,
    /// The body was longer than [`MAX_BODY`].
    pub cut: bool,
    pub redirects: usize,
}

/// GET `raw`, following redirects. The error is the model-facing reason.
pub fn get(raw: &str, allow_local: bool, abort: &AbortSignal) -> Result<Fetched, String> {
    let mut url = parse(raw)?;
    for redirects in 0..=MAX_REDIRECTS {
        if abort.is_aborted() {
            return Err("Aborted.".into());
        }
        if !allow_local {
            check_public(&url)?;
        }
        let response = AGENT
            .get(url.as_str())
            .header("user-agent", USER_AGENT)
            .header("accept", ACCEPT)
            .header("accept-language", "en")
            .call()
            .map_err(|error| match error {
                ureq::Error::Timeout(_) => format!("{url} didn't answer within {}s.", TIMEOUT.as_secs()),
                error => format!("Can't fetch {url}: {error}"),
            })?;
        let status = response.status().as_u16();
        let header = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = header("location")
        {
            let next = url.join(location.trim()).map_err(|error| format!("{url} redirects to an invalid URL `{location}`: {error}"))?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(format!("{url} redirects to {next}; only http and https are fetched."));
            }
            url = next;
            continue;
        }
        let content_type =
            header("content-type").map(|value| value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()).unwrap_or_default();
        let mut body = Vec::new();
        let mut reader = response.into_body().into_reader().take(MAX_BODY as u64 + 1);
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if abort.is_aborted() {
                return Err("Aborted.".into());
            }
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => body.extend_from_slice(&chunk[..n]),
                Err(error) => return Err(format!("Reading {url} failed: {error}")),
            }
        }
        let cut = body.len() > MAX_BODY;
        body.truncate(MAX_BODY);
        return Ok(Fetched { url, status, content_type, body, cut, redirects });
    }
    Err(format!("{raw} redirected more than {MAX_REDIRECTS} times."))
}

/// An absolute http(s) URL.
pub fn parse(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|error| format!("`{raw}` isn't a URL: {error}"))?;
    match url.scheme() {
        "http" | "https" if url.host().is_some() => Ok(url),
        "http" | "https" => Err(format!("`{raw}` has no host.")),
        scheme => Err(format!("Only http and https URLs are fetched, not `{scheme}:`.")),
    }
}

/// Whether `url` names this machine or the local network by name or IP
/// literal, without resolving it (the approval check before the call).
pub fn names_local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => local_name(domain),
        Some(Host::Ipv4(ip)) => is_local(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => is_local(IpAddr::V6(ip)),
        None => false,
    }
}

fn local_name(domain: &str) -> bool {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    domain == "localhost" || [".localhost", ".local", ".internal", ".lan", ".home.arpa"].iter().any(|suffix| domain.ends_with(suffix))
}

/// Refuse a host that is, or resolves to, a local-network address.
fn check_public(url: &Url) -> Result<(), String> {
    let refuse = |what: String| {
        Err(format!(
            "Refused: {what} is on this machine or the local network. Fetch it with `local: true` only if the user wants that; \
             it asks them first."
        ))
    };
    let host = url.host_str().unwrap_or_default();
    if names_local(url) {
        return refuse(host.to_owned());
    }
    if let Some(Host::Domain(domain)) = url.host() {
        let port = url.port_or_known_default().unwrap_or(80);
        let addresses = (domain, port).to_socket_addrs().map_err(|error| format!("Can't resolve {domain}: {error}"))?;
        for address in addresses {
            if is_local(address.ip()) {
                return refuse(format!("{domain} ({})", address.ip()));
            }
        }
    }
    Ok(())
}

/// Loopback, private, link-local (cloud metadata), carrier-grade NAT,
/// unspecified, broadcast, multicast and benchmarking addresses, and IPv6
/// unique-local, link- and site-local ones (IPv4-mapped ones by their IPv4).
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => local_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return local_v4(mapped);
            }
            let first = ip.segments()[0];
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || first & 0xffc0 == 0xfec0
        }
    }
}

fn local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (18..20).contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_http_addresses_pass() {
        for local in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_local(local.parse().unwrap()), "{local}");
        }
        for public in ["8.8.8.8", "1.1.1.1", "2606:4700::1111", "172.32.0.1"] {
            assert!(!is_local(public.parse().unwrap()), "{public}");
        }
        assert!(names_local(&parse("http://localhost:8080/").unwrap()));
        assert!(names_local(&parse("http://printer.local/").unwrap()));
        assert!(names_local(&parse("http://[::1]/").unwrap()));
        assert!(!names_local(&parse("https://docs.rs/").unwrap()));
        assert_eq!(parse("file:///etc/passwd").unwrap_err(), "Only http and https URLs are fetched, not `file:`.");
        assert!(parse("docs.rs").is_err());
        let refused = get("http://127.0.0.1:9/", false, &AbortSignal::default()).err().unwrap();
        assert!(refused.starts_with("Refused: 127.0.0.1 is on this machine"), "{refused}");
    }
}
