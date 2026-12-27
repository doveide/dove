//! Lets a dove that has no sign-in of its own, such as one in a container,
//! use the sign-ins saved on this computer.
//!
//! The other dove sends its requests here with a one-time pass. The relay
//! puts the saved sign-in in the pass's place, sends the request to the
//! provider and streams the answer back, so the sign-in never leaves this
//! process. Only model requests go through: the pass is no use for anything
//! else on the account.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::Duration,
};

use anyhow::Context as _;
use serde_json::json;

use super::CredentialSource;
use crate::{
    http,
    types::{AuthKind, ErrorClass},
};

const ANTHROPIC: &str = "https://api.anthropic.com";
/// The largest request taken: a conversation with many images.
const MAX_BODY: usize = 64 * 1024 * 1024;
/// The request line and headers together.
const MAX_HEAD: u64 = 64 * 1024;
/// How long the other side may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Headers of a request that belong to its connection, or that the relay
/// writes itself.
const OWN_HEADERS: [&str; 9] =
    ["host", "connection", "content-length", "transfer-encoding", "accept-encoding", "expect", "authorization", "x-api-key", "cookie"];

/// A relay that has its address and pass, and isn't answering yet.
pub struct Relay {
    listener: TcpListener,
    pass: String,
}

impl Relay {
    pub fn bind(address: SocketAddr) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(address).with_context(|| format!("can't listen on {address}"))?;
        Ok(Self { listener, pass: format!("{:032x}{:032x}", rand::random::<u128>(), rand::random::<u128>()) })
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// What a request must carry as its bearer token.
    pub fn pass(&self) -> &str {
        &self.pass
    }

    /// Answer requests with the sign-ins in `auth` until the process ends.
    pub fn serve(self, auth: Arc<dyn CredentialSource>) {
        self.serve_to(auth, ANTHROPIC);
    }

    fn serve_to(self, auth: Arc<dyn CredentialSource>, anthropic: &str) {
        let pass: Arc<str> = self.pass.into();
        let anthropic: Arc<str> = anthropic.into();
        for stream in self.listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(error) => {
                    log::warn!("relay: a connection failed: {error}");
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
            };
            let (auth, pass, anthropic) = (auth.clone(), pass.clone(), anthropic.clone());
            thread::spawn(move || {
                if let Err(error) = answer(stream, &*auth, &pass, &anthropic) {
                    log::debug!("relay: the other side went away: {error}");
                }
            });
        }
    }
}

struct Request {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// Why a request isn't passed on: the status and what to say.
type Refusal = (u16, String);

fn answer(mut stream: TcpStream, auth: &dyn CredentialSource, pass: &str, anthropic: &str) -> io::Result<()> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    let response = match read_request(&stream, pass).and_then(|request| pass_on(&request, auth, anthropic)) {
        Ok(response) => response,
        Err((status, message)) => {
            let body = json!({ "type": "error", "error": { "type": "relay_error", "message": message } }).to_string();
            write!(
                stream,
                "HTTP/1.1 {status} Refused\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )?;
            return stream.flush();
        }
    };

    write!(stream, "HTTP/1.1 {} Relayed\r\ntransfer-encoding: chunked\r\nconnection: close\r\n", response.status().as_u16())?;
    for (name, value) in response.headers() {
        let name = name.as_str();
        if matches!(name, "content-type" | "retry-after" | "retry-after-ms" | "request-id") || name.starts_with("anthropic-ratelimit-") {
            write!(stream, "{name}: ")?;
            stream.write_all(value.as_bytes())?;
            stream.write_all(b"\r\n")?;
        }
    }
    stream.write_all(b"\r\n")?;
    let mut answer = response.into_body().into_reader();
    let mut part = vec![0; 16 * 1024];
    loop {
        // An answer that breaks off ends without the last chunk, so the
        // other side sees that it broke off too.
        let read = answer.read(&mut part)?;
        write!(stream, "{read:x}\r\n")?;
        stream.write_all(&part[..read])?;
        stream.write_all(b"\r\n")?;
        stream.flush()?;
        if read == 0 {
            return Ok(());
        }
    }
}

fn read_request(stream: &TcpStream, pass: &str) -> Result<Request, Refusal> {
    let cut_off = |error: io::Error| (400, format!("the request broke off: {error}"));
    let mut reader = BufReader::new(stream);
    let mut head = (&mut reader).take(MAX_HEAD);
    let mut first = String::new();
    head.read_line(&mut first).map_err(cut_off)?;
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if head.read_line(&mut line).map_err(cut_off)? == 0 {
            return Err((400, "the request's headers are cut off or too long".into()));
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let header = |wanted: &str| headers.iter().find(|(name, _)| name == wanted).map(|(_, value)| value.as_str());

    let given = header("authorization").and_then(|value| value.strip_prefix("Bearer ")).unwrap_or_default();
    if !same(given, pass) {
        return Err((401, "the relay doesn't know this pass".into()));
    }
    let mut words = first.split_whitespace();
    let (method, target) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
    let path = target.split('?').next().unwrap_or_default();
    if (method, path) != ("POST", "/anthropic/v1/messages") {
        return Err((404, "the relay passes on model requests only".into()));
    }
    let length = header("content-length").and_then(|value| value.parse::<usize>().ok());
    let Some(length) = length else { return Err((411, "the request doesn't say how long it is".into())) };
    if length > MAX_BODY {
        return Err((413, "the request is too large for the relay".into()));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(cut_off)?;
    Ok(Request { headers, body })
}

/// Compared in full whatever the first difference, so the time taken says
/// nothing about the pass.
fn same(given: &str, pass: &str) -> bool {
    given.len() == pass.len() && given.bytes().zip(pass.bytes()).fold(0, |differs, (a, b)| differs | (a ^ b)) == 0
}

fn pass_on(request: &Request, auth: &dyn CredentialSource, anthropic: &str) -> Result<ureq::http::Response<ureq::Body>, Refusal> {
    let sign_in =
        auth.resolve(super::anthropic::PROVIDER).map_err(|error| (503, format!("the saved Claude sign-in can't be used: {error:#}")))?;
    // The request is shaped for a subscription; an API key wouldn't fit it.
    let Some(sign_in) = sign_in.filter(|sign_in| sign_in.kind == AuthKind::OAuth) else {
        return Err((503, "dove on this computer isn't signed in to Claude".into()));
    };
    let mut call = http::agent().post(format!("{anthropic}/v1/messages"));
    for (name, value) in &request.headers {
        if !OWN_HEADERS.contains(&name.as_str()) {
            call = call.header(name.as_str(), value.as_str());
        }
    }
    call = call.header("authorization", format!("Bearer {}", sign_in.token));
    let response = call.send(request.body.as_slice()).map_err(|error| (502, format!("Claude can't be reached: {error}")))?;
    if response.status().as_u16() == 401
        && let Some(id) = sign_in.credential_id
    {
        auth.report_failure(id, ErrorClass::Auth);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{auth::common::test_server, types::ResolvedAuth};

    #[derive(Default)]
    struct Saved {
        api_key: bool,
        rejected: Mutex<Vec<i64>>,
    }

    impl CredentialSource for Saved {
        fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
            let kind = if self.api_key { AuthKind::ApiKey } else { AuthKind::OAuth };
            Ok((provider == "anthropic").then(|| ResolvedAuth {
                kind,
                token: "real-token".into(),
                credential_id: Some(7),
                ..Default::default()
            }))
        }

        fn report_failure(&self, credential_id: i64, _class: ErrorClass) {
            self.rejected.lock().unwrap().push(credential_id);
        }
    }

    /// The relay's address and pass, and what the provider behind it saw.
    fn relay(saved: Arc<Saved>, status: u16) -> (SocketAddr, String, test_server::Seen) {
        let (provider, seen) = test_server::serve(move |_| (status, r#"{"answer":"hello"}"#.into()));
        let relay = Relay::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let (address, pass) = (relay.address().unwrap(), relay.pass().to_owned());
        thread::spawn(move || relay.serve_to(saved, &provider));
        (address, pass, seen)
    }

    fn send(address: SocketAddr, first: &str, pass: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "{first} HTTP/1.1\r\nHost: relay\r\nAuthorization: Bearer {pass}\r\nX-Api-Key: other\r\nanthropic-beta: one,two\r\nContent-Length: 13\r\n\r\n{{\"model\":\"m\"}}"
        )
        .unwrap();
        let mut answer = String::new();
        // A refusal can close the connection before the body was read.
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn a_model_request_goes_out_with_the_saved_sign_in() {
        let (address, pass, seen) = relay(Arc::default(), 200);
        let answer = send(address, "POST /anthropic/v1/messages", &pass);
        assert!(answer.starts_with("HTTP/1.1 200 ") && answer.contains(r#"{"answer":"hello"}"#), "{answer}");
        assert!(!answer.contains("real-token"));
        let seen = seen.lock().unwrap();
        assert_eq!((seen[0].path.as_str(), seen[0].body.as_str()), ("/v1/messages", r#"{"model":"m"}"#));
        assert_eq!(seen[0].header("authorization"), Some("Bearer real-token"));
        assert_eq!(seen[0].header("anthropic-beta"), Some("one,two"));
        assert!(seen[0].header("x-api-key").is_none());
        assert!(seen[0].headers.iter().all(|(_, value)| !value.contains(&pass)), "the pass stays here");
    }

    #[test]
    fn a_wrong_pass_or_another_path_never_reaches_the_provider() {
        let (address, pass, seen) = relay(Arc::default(), 200);
        for wrong in ["", "real-token", &pass[1..]] {
            assert!(send(address, "POST /anthropic/v1/messages", wrong).starts_with("HTTP/1.1 401 "));
        }
        for first in ["GET /anthropic/v1/messages", "POST /anthropic/v1/organizations", "POST /anthropic/v1/messages/../files"] {
            assert!(send(address, first, &pass).starts_with("HTTP/1.1 404 "), "{first}");
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_rejected_sign_in_is_reported_and_an_api_key_is_never_sent() {
        let saved = Arc::new(Saved::default());
        let (address, pass, _) = relay(saved.clone(), 401);
        assert!(send(address, "POST /anthropic/v1/messages", &pass).starts_with("HTTP/1.1 401 "));
        assert_eq!(*saved.rejected.lock().unwrap(), [7]);

        let (address, pass, seen) = relay(Arc::new(Saved { api_key: true, ..Default::default() }), 200);
        assert!(send(address, "POST /anthropic/v1/messages", &pass).starts_with("HTTP/1.1 503 "));
        assert!(seen.lock().unwrap().is_empty());
    }
}
