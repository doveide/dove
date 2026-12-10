//! What a server serves on the port `service start` waited for.
//!
//! A port that answers says a process listens there, not that its pages
//! work: a dev server takes connections while everything it serves is its
//! error page. So once the port answers, `start` asks it for `/` once
//! ([`first_page`]; `ready_http: false` keeps it from asking) and puts the
//! first response in its result: the status line, and for an error status
//! the readable part of the body ([`excerpt`]; only an error's body is
//! read). A 5xx is a [`WaitReason::ServesError`]: the start failed, though
//! the service runs. A 502, 503 or 504 is asked for again for a moment
//! first: a proxy answers so while what it fronts comes up.
//!
//! Not every port speaks HTTP (a database, a game server, TLS only), and
//! such a port is neither an error nor worth waiting for: [`decide`] tells
//! from the first bytes that come back. An answer that isn't an HTTP/1
//! response, or a connection closed without a word, leaves the service
//! ready, and the result names the request that was made
//! ([`FirstPage::NotHttp`], [`FirstPage::HungUp`]: the request may also
//! have killed the server). A port that sends nothing is given up on
//! [`SILENCE`] after the service last worked (a dev server compiling its
//! first page prints nothing until it is done), [`PATIENCE`] at most.
//!
//! The request is written by hand on a `TcpStream`: the decision is about
//! the raw bytes, which an HTTP client would turn into one error.

use std::{
    io::{ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use dove_llm::Json;

use super::WaitReason;
use crate::tools::{util, web::html};

/// No byte back, and no work by the service, for this long: the port
/// doesn't answer HTTP.
const SILENCE: Duration = Duration::from_secs(1);
/// The longest the first byte is waited for, however busy the service is.
const PATIENCE: Duration = Duration::from_secs(20);
/// Once an error's response began, the rest of it is read for this long
/// at most.
const REST: Duration = Duration::from_secs(3);
/// A proxy answers 502, 503 or 504 while what it fronts is still coming
/// up, and a server may answer 503 while it starts: such an answer is
/// asked for again, every [`RETRY`], until the start's own deadline.
const RETRY: Duration = Duration::from_millis(300);
/// A response's head longer than this is no response.
const MAX_HEAD: usize = 32 * 1024;
const REASON_CHARS: usize = 80;
const LOCATION_CHARS: usize = 200;
/// How often the service is asked whether it works, while nothing comes.
const LOOK: Duration = Duration::from_millis(250);
const SLICE: Duration = Duration::from_millis(50);
/// Body bytes read: an error page's message is near its top, or (Next.js)
/// in a script at its end.
const MAX_BODY: usize = 512 * 1024;
const EXCERPT_LINES: usize = 8;
const EXCERPT_LINE_CHARS: usize = 240;
const EXCERPT_CHARS: usize = 700;

/// What the bytes a port sent back to an HTTP/1.1 request say of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spoke {
    /// Too few bytes to tell, and more may come.
    Undecided,
    /// An HTTP/1.x response: the bytes start with its status line.
    Http,
    /// HTTP/2 only: it answered with its own first frame (SETTINGS).
    Http2,
    /// TLS: it answered with a TLS record (an alert).
    Tls,
    /// Something else: a database's greeting, an echo, a protocol's error.
    Other,
    /// Nothing, and it closed the connection.
    HungUp,
    /// Nothing for as long as it was waited for.
    Silent,
}

/// Whether more bytes may come from a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The connection is open, and the wait goes on.
    Open,
    /// It closed the connection.
    Closed,
    /// The wait is over.
    GaveUp,
}

/// What `bytes`, all a port sent so far in answer to an HTTP/1.1 request,
/// say of it, given whether more may come.
pub(crate) fn decide(bytes: &[u8], end: End) -> Spoke {
    const HTTP1: &[u8] = b"HTTP/1.";
    // Not enough of what it may be: wait for more, unless that is all.
    let short = if end == End::Open { Spoke::Undecided } else { Spoke::Other };
    let Some(&first) = bytes.first() else {
        return match end {
            End::Open => Spoke::Undecided,
            End::Closed => Spoke::HungUp,
            End::GaveUp => Spoke::Silent,
        };
    };
    let common = bytes.len().min(HTTP1.len());
    if bytes[..common] == HTTP1[..common] {
        // `HTTP/1.1 500`
        return match bytes.get(..12) {
            Some(line) if line[7].is_ascii_digit() && line[8] == b' ' && line[9..].iter().all(u8::is_ascii_digit) => Spoke::Http,
            Some(_) => Spoke::Other,
            None => short,
        };
    }
    match first {
        // A TLS record: an alert or a handshake, of version 3.x.
        0x15 | 0x16 => match bytes.get(1..3) {
            Some([3, 0..=4]) => Spoke::Tls,
            Some(_) => Spoke::Other,
            None => short,
        },
        // An HTTP/2 frame: 24 bits of length, the type (SETTINGS, of six
        // bytes a setting), flags, and stream 0.
        0 => match bytes.get(..9) {
            Some(frame) if frame[3] == 4 && frame[5..] == [0; 4] && ((usize::from(frame[1]) << 8) | usize::from(frame[2])) % 6 == 0 => {
                Spoke::Http2
            }
            Some(_) => Spoke::Other,
            None => short,
        },
        _ => Spoke::Other,
    }
}

/// The head of an HTTP/1 response.
#[derive(Debug, PartialEq, Eq)]
struct Head {
    status: u16,
    /// The server's reason phrase, else the usual one for the status.
    reason: String,
    location: Option<String>,
    content_type: String,
    length: Option<usize>,
    chunked: bool,
    /// Where the body starts in the bytes.
    body: usize,
}

/// The head of the response in `bytes`, once it is all there. An
/// informational response before it (`103 Early Hints`) is skipped.
fn head(bytes: &[u8]) -> Option<Head> {
    let mut from = 0;
    let (text, status, body) = loop {
        let rest = bytes.get(from..)?;
        let end = rest.windows(4).position(|window| window == b"\r\n\r\n").map(|at| (at, at + 4));
        let (end, body) = end.or_else(|| rest.windows(2).position(|window| window == b"\n\n").map(|at| (at, at + 2)))?;
        let text = String::from_utf8_lossy(&rest[..end]);
        let status: u16 = text.lines().next()?.split(' ').nth(1)?.parse().ok()?;
        if (100..200).contains(&status) && status != 101 {
            from += body;
            continue;
        }
        break (text, status, from + body);
    };
    let mut lines = text.lines();
    let reason = lines.next()?.splitn(3, ' ').nth(2).map(str::trim).filter(|reason| !reason.is_empty());
    let usual = || http::StatusCode::from_u16(status).ok().and_then(|code| code.canonical_reason()).unwrap_or_default();
    let mut head = Head {
        status,
        reason: reason.unwrap_or_else(usual).to_owned(),
        location: None,
        content_type: String::new(),
        length: None,
        chunked: false,
        body,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "location" => head.location = Some(value.to_owned()),
            "content-type" => head.content_type = value.to_ascii_lowercase(),
            "content-length" => head.length = value.parse().ok(),
            "transfer-encoding" => head.chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    Some(head)
}

impl Head {
    /// Whether `bytes` hold all of the response, or as much as is read.
    fn complete(&self, bytes: &[u8]) -> bool {
        let body = &bytes[self.body..];
        let bodiless = self.status < 200 || matches!(self.status, 204 | 304);
        let whole = if self.chunked {
            body == b"0\r\n\r\n" || body.ends_with(b"\r\n0\r\n\r\n")
        } else {
            self.length.is_some_and(|length| body.len() >= length)
        };
        bodiless || whole || body.len() >= MAX_BODY
    }

    /// The body in `bytes`, as far as it came: chunks joined.
    fn body(&self, bytes: &[u8]) -> Vec<u8> {
        let mut rest = &bytes[self.body..];
        if !self.chunked {
            return rest[..self.length.map_or(rest.len(), |length| length.min(rest.len()))].to_vec();
        }
        let mut body = Vec::new();
        while let Some(line) = rest.windows(2).position(|window| window == b"\r\n") {
            let size =
                std::str::from_utf8(&rest[..line]).ok().and_then(|size| usize::from_str_radix(size.split(';').next()?.trim(), 16).ok());
            let Some(size) = size.filter(|size| *size > 0) else { break };
            let chunk = &rest[line + 2..];
            body.extend_from_slice(&chunk[..size.min(chunk.len())]);
            rest = size.checked_add(2).and_then(|end| chunk.get(end..)).unwrap_or_default();
        }
        body
    }
}

/// The readable part of an error response's `body`: the message of a dev
/// server's error page rather than its markup, a JSON error's message,
/// else the text; a few lines at most.
pub(crate) fn excerpt(content_type: &str, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    let json = content_type.contains("json") || (!content_type.contains("html") && text.starts_with(['{', '[']));
    let lines = if json {
        json_message(text)
    } else if content_type.contains("html") || text.starts_with('<') {
        Some(html_message(text))
    } else {
        None
    };
    let lines = lines.unwrap_or_else(|| text.lines().map(html::collapse).filter(|line| !line.is_empty()).collect());
    let mut out = String::new();
    for line in lines.iter().take(EXCERPT_LINES) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&util::truncate_chars(line, EXCERPT_LINE_CHARS).0);
    }
    let (out, cut) = util::truncate_chars(&out, EXCERPT_CHARS);
    if lines.len() > EXCERPT_LINES && !cut { format!("{out}\n[…]") } else { out.into_owned() }
}

/// The message of a JSON error body (`message`, `error`, `detail`, …,
/// nested or not), else the JSON on one line; `None` when it isn't JSON.
fn json_message(text: &str) -> Option<Vec<String>> {
    fn message(value: &Json) -> Option<&str> {
        match value {
            Json::String(text) => Some(text.as_str()).filter(|text| !text.trim().is_empty()),
            Json::Object(map) => ["message", "error", "detail", "title", "reason", "errors"].iter().find_map(|key| message(map.get(*key)?)),
            Json::Array(items) => items.first().and_then(message),
            _ => None,
        }
    }
    let value: Json = serde_json::from_str(text).ok()?;
    let lines = match message(&value) {
        Some(found) if !value.is_string() => found.lines().map(html::collapse).filter(|line| !line.is_empty()).collect(),
        _ => vec![value.to_string()],
    };
    Some(lines)
}

/// The JSON value that follows `marker` in `text`.
fn json_after(text: &str, marker: &str) -> Option<Json> {
    let rest = &text[text.find(marker)? + marker.len()..];
    serde_json::Deserializer::from_str(rest).into_iter::<Json>().next()?.ok()
}

/// An error as a reader wants it: `name: message`, and for a message of
/// one line, which says nothing of where, the first frame of `stack`
/// (` at …`). A longer message (a compiler's, with its code frame) is
/// given as it is.
fn error_lines(name: Option<&str>, message: &str, stack: Option<&str>) -> Vec<String> {
    let mut lines: Vec<String> = message.lines().map(html::collapse).filter(|line| !line.is_empty()).collect();
    if let [only] = lines.as_mut_slice() {
        if let Some(name) = name.filter(|name| !only.starts_with(name)) {
            *only = format!("{name}: {only}");
        }
        let frame = stack.and_then(|stack| stack.lines().map(str::trim).find(|line| line.starts_with("at ")));
        lines.extend(frame.map(str::to_owned));
    }
    lines
}

/// The error among the rows of React's server components data, which
/// Next.js's app router sends in `self.__next_f.push([1, "…rows…"])`
/// scripts: `34:E{"name":"TypeError","message":"…","stack":[["Page",…]],"env":"Server"}`.
fn flight_error(page: &str) -> Option<Vec<String>> {
    const PUSH: &str = "__next_f.push(";
    let mut rest = page;
    while let Some(at) = rest.find(PUSH) {
        rest = &rest[at + PUSH.len()..];
        let chunk = serde_json::Deserializer::from_str(rest).into_iter::<Json>().next().and_then(Result::ok);
        let rows = chunk.as_ref().and_then(|chunk| chunk[1].as_str()).unwrap_or_default();
        let error = rows.lines().find_map(|row| serde_json::from_str::<Json>(row.split_once(':')?.1.strip_prefix('E')?).ok());
        if let Some(error) = error
            && let Some(message) = error["message"].as_str()
        {
            let mut lines = error_lines(error["name"].as_str(), message, None);
            if let Some(function) = error["stack"][0][0].as_str() {
                let on = error["env"].as_str().map(|env| format!(" ({env})")).unwrap_or_default();
                lines.push(format!("at {function}{on}"));
            }
            return Some(lines);
        }
    }
    None
}

/// The message of an HTML error page: what its framework put in a script
/// for its overlay (Vite, Next.js), else the page's own text, title first.
fn html_message(page: &str) -> Vec<String> {
    // Vite's dev server: the page is empty, and a script hands `error` to
    // the overlay.
    if page.contains("ErrorOverlay")
        && let Some(error) = json_after(page, "const error = ")
        && let Some(message) = error["message"].as_str()
    {
        let mut lines = error_lines(None, message, error["stack"].as_str());
        if let (Some(plugin), Some(first)) = (error["plugin"].as_str(), lines.first_mut()) {
            *first = format!("[plugin:{plugin}] {first}");
        }
        return lines;
    }
    // Next.js, the app router: the error is a row of the page's data.
    if let Some(lines) = flight_error(page) {
        return lines;
    }
    // Next.js, the pages router, and a build error under either: the
    // error travels in the page's data for its overlay.
    if let Some(at) = page.find("id=\"__NEXT_DATA__\"")
        && let Some(data) = json_after(&page[at..], ">")
        && let Some(message) = data["err"]["message"].as_str()
    {
        return error_lines(data["err"]["name"].as_str(), message, data["err"]["stack"].as_str());
    }
    let document = html::parse(page);
    let title = html::find(&document, &|node| html::tag(node) == Some("title"));
    let title = title.map(|title| html::collapse(&html::lines(&title).join(" "))).filter(|title| !title.is_empty());
    // A debug page says its message more than once: the first time counts.
    let mut seen = std::collections::HashSet::new();
    let mut lines: Vec<String> = html::lines(&document).into_iter().filter(|line| seen.insert(line.clone())).collect();
    // A title the page repeats (`Error`, before `ReferenceError: …`), or
    // that repeats the page's message with a suffix, adds nothing.
    let repeats =
        |title: &str| lines.iter().any(|line| line.contains(title) || (title.contains(line.as_str()) && line.len() * 2 >= title.len()));
    if let Some(title) = title
        && !repeats(&title)
    {
        lines.insert(0, title);
    }
    lines
}

/// One response of the server.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Response {
    /// `http://localhost:5173/`.
    url: String,
    status: u16,
    reason: String,
    location: Option<String>,
    /// [`excerpt`] of an error's body; empty otherwise.
    excerpt: String,
}

impl Response {
    /// `GET http://localhost:5173/ → 302 Found, to /login`.
    fn line(&self) -> String {
        let reason =
            if self.reason.is_empty() { String::new() } else { format!(" {}", util::truncate_chars(&self.reason, REASON_CHARS).0) };
        let to = match &self.location {
            Some(location) if (300..400).contains(&self.status) => format!(", to {}", util::truncate_chars(location, LOCATION_CHARS).0),
            _ => String::new(),
        };
        format!("GET {} → {}{reason}{to}", self.url, self.status)
    }
}

/// The path (and query) on the same server that `response` redirects to.
fn same_host_hop(response: &Response, port: u16) -> Option<String> {
    if !(300..400).contains(&response.status) {
        return None;
    }
    let to = url::Url::parse(&response.url).ok()?.join(response.location.as_deref()?).ok()?;
    let local = matches!(to.host_str()?, "localhost" | "127.0.0.1" | "[::1]");
    (to.scheme() == "http" && local && to.port_or_known_default() == Some(port)).then(|| match to.query() {
        Some(query) => format!("{}?{query}", to.path()),
        None => to.path().to_owned(),
    })
}

/// What `service start` says of the first page of the server on its port.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FirstPage {
    /// The first page is an error: the start failed.
    Error(WaitReason),
    /// It answered, in words for the line that says the service is ready:
    /// `GET http://localhost:5173/ → 200 OK`.
    Answered(String),
    /// It closed the connection without a word: a port that speaks
    /// something else, or a server the request killed.
    HungUp,
    /// It answered with something that is not HTTP.
    NotHttp,
    /// It said nothing for as long as it was waited for.
    Silent,
}

/// What `responses` (the first, and the one its redirect led to) come to.
fn report(responses: &[Response]) -> FirstPage {
    let Some(last) = responses.last() else { return FirstPage::Silent };
    let said = responses.iter().map(Response::line).collect::<Vec<_>>().join("; ");
    if last.status >= 500 {
        return FirstPage::Error(WaitReason::ServesError { response: said, status: last.status, excerpt: last.excerpt.clone() });
    }
    // A 4xx may be how this server answers `/` (an API without a page
    // there): said, with what the body says, and no failure.
    let about = last.excerpt.replace('\n', " — ");
    FirstPage::Answered(if about.is_empty() { said } else { format!("{said} ({})", util::truncate_chars(&about, 300).0) })
}

/// The first page of the server on localhost's `port`, which just began
/// to answer: one `GET /`, and one more after a redirect to the same
/// server. Waits for an answer while `working` says the service is busy,
/// at most until `deadline` or `aborted`; a 502, 503 or 504 is asked for
/// again until then.
pub(crate) fn first_page(port: u16, deadline: Instant, working: &mut dyn FnMut() -> bool, aborted: &dyn Fn() -> bool) -> FirstPage {
    let mut responses: Vec<Response> = Vec::new();
    let mut path = "/".to_owned();
    loop {
        match get(port, &path, deadline, working, aborted) {
            // What it fronts, or the server itself, may still be coming up:
            // ask again. One that still answers so at the deadline is the
            // answer.
            Ok(response) if matches!(response.status, 502..=504) && Instant::now() + RETRY < deadline && !aborted() => {
                std::thread::sleep(RETRY);
            }
            Ok(response) => {
                let hop = if responses.is_empty() { same_host_hop(&response, port) } else { None };
                responses.push(response);
                match hop {
                    Some(to) => path = to,
                    None => break,
                }
            }
            Err(Spoke::Http2) if responses.is_empty() => {
                return FirstPage::Answered("it speaks HTTP/2 only, so its first page was not checked".into());
            }
            Err(Spoke::Tls) if responses.is_empty() => {
                return FirstPage::Answered(format!("it speaks TLS (https://localhost:{port}/), so its first page was not checked"));
            }
            Err(Spoke::HungUp) if responses.is_empty() => return FirstPage::HungUp,
            Err(Spoke::Other) if responses.is_empty() => return FirstPage::NotHttp,
            Err(_) => break,
        }
    }
    report(&responses)
}

/// `GET path` on localhost's `port`: the response, or what the port spoke
/// instead of HTTP/1.
fn get(port: u16, path: &str, deadline: Instant, working: &mut dyn FnMut() -> bool, aborted: &dyn Fn() -> bool) -> Result<Response, Spoke> {
    let connect = |ip: IpAddr| TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(200)).ok();
    let mut stream = connect(IpAddr::V4(Ipv4Addr::LOCALHOST)).or_else(|| connect(IpAddr::V6(Ipv6Addr::LOCALHOST))).ok_or(Spoke::HungUp)?;
    let _ = stream.set_read_timeout(Some(SLICE));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nUser-Agent: dove (service start)\r\nAccept: text/html,*/*;q=0.8\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|_| Spoke::HungUp)?;
    let sent = Instant::now();
    // When the service last worked, as far as the looks saw.
    let (mut busy, mut looked) = (sent, sent);
    let mut began = None;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let mut end = match stream.read(&mut buffer) {
            Ok(0) => End::Closed,
            Ok(read) => {
                bytes.extend_from_slice(&buffer[..read]);
                End::Open
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => End::Open,
            Err(_) => End::Closed,
        };
        let now = Instant::now();
        if end == End::Open && (now >= deadline || aborted()) {
            end = End::GaveUp;
        }
        match decide(&bytes, end) {
            Spoke::Http => {
                let parsed = head(&bytes);
                if parsed.is_none() && bytes.len() > MAX_HEAD {
                    return Err(Spoke::Other);
                }
                // Only an error's body is read: a page that works is not
                // quoted, and may never end (a stream).
                let enough = parsed.as_ref().is_some_and(|head| head.status < 400 || head.complete(&bytes));
                if !(enough || end != End::Open || now.duration_since(*began.get_or_insert(now)) >= REST) {
                    continue;
                }
                let head = parsed.ok_or(Spoke::Other)?;
                let excerpt = if head.status >= 400 { excerpt(&head.content_type, &head.body(&bytes)) } else { String::new() };
                return Ok(Response {
                    url: format!("http://localhost:{port}{path}"),
                    status: head.status,
                    reason: head.reason,
                    location: head.location,
                    excerpt,
                });
            }
            Spoke::Undecided => {
                if now.duration_since(looked) >= LOOK {
                    looked = now;
                    if working() {
                        busy = now;
                    }
                }
                if now.duration_since(busy) >= SILENCE || now.duration_since(sent) >= PATIENCE {
                    return Err(decide(&bytes, End::GaveUp));
                }
            }
            spoke => return Err(spoke),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision, from the bytes that came back: a row is what a kind
    /// of server answers `GET / HTTP/1.1` with, and whether more may come.
    #[test]
    fn what_a_port_speaks_is_told_from_its_first_bytes() {
        use End::{Closed, GaveUp, Open};
        let rows: &[(&str, &[u8], End, Spoke)] = &[
            ("an HTTP/1.1 response", b"HTTP/1.1 500 Internal Server Error\r\n\r\n", Open, Spoke::Http),
            ("an HTTP/1.0 one, with no reason", b"HTTP/1.0 200\r\n", Open, Spoke::Http),
            ("its status line still arriving", b"HTTP/1.1 5", Open, Spoke::Undecided),
            ("its first bytes", b"HT", Open, Spoke::Undecided),
            ("no more than those first bytes", b"HT", Closed, Spoke::Other),
            ("a version that isn't one", b"HTTP/1.x 200 OK", Open, Spoke::Other),
            ("a status that isn't one", b"HTTP/1.1 OK 200\r\n", Open, Spoke::Other),
            // An h2c-only server (gRPC) refuses the request: SETTINGS, then GOAWAY.
            ("HTTP/2: an empty SETTINGS frame", &[0, 0, 0, 4, 0, 0, 0, 0, 0], Open, Spoke::Http2),
            (
                "HTTP/2: SETTINGS with a setting, then GOAWAY",
                &[0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 100, 0, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                Closed,
                Spoke::Http2,
            ),
            ("the start of an HTTP/2 frame", &[0, 0, 6, 4], Open, Spoke::Undecided),
            ("zeros that are no SETTINGS frame", &[0, 0, 5, 1, 0, 0, 0, 0, 1], Open, Spoke::Other),
            // A TLS server's answer to plain text: a fatal alert.
            ("a TLS alert", &[0x15, 3, 3, 0, 2, 2, 0x46], Closed, Spoke::Tls),
            ("a TLS 1.0 alert, more to come", &[0x15, 3, 1, 0, 2, 2, 10], Open, Spoke::Tls),
            ("a TLS record's first byte", &[0x15], Open, Spoke::Undecided),
            ("0x15 that starts no TLS record", &[0x15, b'a', b'b'], Open, Spoke::Other),
            ("silence so far", b"", Open, Spoke::Undecided),
            ("silence to the end of the wait", b"", GaveUp, Spoke::Silent),
            ("the connection closed without a word", b"", Closed, Spoke::HungUp),
            // Written from the protocols, like the HTTP/2 and TLS rows: a
            // line protocol's error, a binary greeting (a length, then text).
            ("a line protocol's error", b"-ERR unknown command\r\n", Open, Spoke::Other),
            ("a binary greeting", &[0x4a, 0, 0, 0, 0x0a, b'8', b'.', b'0'], Open, Spoke::Other),
            ("an echo", b"GET / HTTP/1.1\r\nHost: localhost:7\r\n", Open, Spoke::Other),
            ("garbage", &[0xff, 0xfe, 0x00, 0x12], GaveUp, Spoke::Other),
        ];
        for (what, bytes, end, spoke) in rows {
            assert_eq!(decide(bytes, *end), *spoke, "{what}");
        }
    }

    #[test]
    fn a_response_is_read_by_its_length_its_chunks_or_its_end() {
        let sized = b"HTTP/1.1 404 Not Found\r\nContent-Type: Text/Plain\r\nContent-Length: 5\r\n\r\nnope!extra";
        let parsed = head(sized).unwrap();
        assert_eq!((parsed.status, parsed.reason.as_str(), parsed.content_type.as_str()), (404, "Not Found", "text/plain"));
        assert!(parsed.complete(sized) && !parsed.complete(&sized[..sized.len() - 8]));
        assert_eq!(parsed.body(sized), b"nope!");
        // No reason phrase: the usual one. Bare line feeds.
        let bare = b"HTTP/1.0 503\nLocation: /later\n\nbusy";
        let parsed = head(bare).unwrap();
        assert_eq!((parsed.reason.as_str(), parsed.location.as_deref()), ("Service Unavailable", Some("/later")));
        assert!(!parsed.complete(bare), "it ends when the connection does");
        assert_eq!(parsed.body(bare), b"busy");
        let chunked = b"HTTP/1.1 500 Oops\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nboom\r\n6;x=1\r\n at /a\r\n0\r\n\r\n";
        let parsed = head(chunked).unwrap();
        assert!(parsed.complete(chunked) && !parsed.complete(&chunked[..chunked.len() - 5]));
        assert_eq!(parsed.body(chunked), b"boom at /a");
        assert_eq!(parsed.body(&chunked[..chunked.len() - 10]), b"boom at", "as far as it came");
        assert!(head(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap().complete(b"HTTP/1.1 204 No Content\r\n\r\n"));
        assert_eq!(head(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n"), None, "the head is still arriving");
    }

    /// The error pages of dev servers as they answered `GET /` (recorded
    /// with the versions named; the project's folder written as `/app`,
    /// stacks cut to two frames, Next.js's chunk scripts and Django's
    /// stylesheet left out): the message comes out, not the markup.
    #[test]
    fn an_error_pages_message_is_read_out_of_its_markup() {
        let html = |page: &str| excerpt("text/html; charset=utf-8", page.as_bytes());
        // Vite 8.4: a plugin threw while it served `index.html`. It sends
        // no content type.
        assert_eq!(
            excerpt("", include_bytes!("recorded/vite-500.html")),
            "[plugin:shop-data] connect ECONNREFUSED 127.0.0.1:5432\n\
             at BasicMinimalPluginContext.transformIndexHtml (/app/vite.config.js:4:9)"
        );
        // Next.js 16.5, pages router: `getServerSideProps` threw.
        assert_eq!(
            html(include_str!("recorded/next-pages-500.html")),
            "Error: connect ECONNREFUSED 127.0.0.1:5432\n\
             at getServerSideProps (/app/.next/dev/server/chunks/ssr/[root-of-the-server]__0crgqz21dwl7a._.js:13:11)"
        );
        // Next.js 16.5, app router: a server component threw.
        assert_eq!(
            html(include_str!("recorded/next-app-500.html")),
            "TypeError: Cannot read properties of undefined (reading 'map')\nat Page (Server)"
        );
        // Next.js 16.5: the page doesn't compile.
        assert_eq!(
            html(include_str!("recorded/next-build-500.html")),
            "./app/page.js:4:1\n\
             Error: Expected '>', got '}'\n\
             2 | const items = ['a', 'b'];\n\
             3 | return <ul>{items.map((item) => <li key={item}>{item}</li>)}</ul\n\
             > 4 | }\n\
             | ^\n\
             5 |\n\
             Parsing ecmascript source code failed"
        );
        // Express 5.3: a route threw.
        assert_eq!(
            html(include_str!("recorded/express-500.html")),
            "ReferenceError: db is not defined\n\
             at /app/server.js:3:39\n\
             at Layer.handleRequest (/app/node_modules/router/lib/layer.js:169:33)\n\
             at next (/app/node_modules/router/lib/route.js:163:13)\n\
             at Route.dispatch (/app/node_modules/router/lib/route.js:123:3)"
        );
        // Django 6.1's debug page: a view threw.
        assert_eq!(
            html(include_str!("recorded/django-500.html")),
            "NameError at /\n\
             name 'render_home' is not defined\n\
             Request Method: GET\n\
             Request URL: http://127.0.0.1:5316/\n\
             Django Version: 6.1.4\n\
             Exception Type: NameError\n\
             Exception Value:\n\
             Exception Location: /app/dj.py, line 6, in home\n\
             […]"
        );
        // Flask 3.1 (Werkzeug's debugger): a view threw.
        assert_eq!(
            html(include_str!("recorded/flask-500.html")),
            "NameError\n\
             NameError: name 'render_home' is not defined\n\
             Traceback (most recent call last)\n\
             File \"/app/venv/Lib/site-packages/flask/app.py\", line 1536, in __call__\n\
             ) -> cabc.Iterable[bytes]:\n\
             \"\"\"The WSGI server calls the Flask application object as the\n\
             WSGI application. This calls :meth:`wsgi_app`, which can be\n\
             wrapped to apply middleware.\n\
             […]"
        );
        // A title the page doesn't repeat is its first line.
        assert_eq!(html("<title>502 Bad Gateway</title><center>nginx/1.27</center>"), "502 Bad Gateway\nnginx/1.27");
    }

    #[test]
    fn json_and_text_errors_are_read_as_they_are() {
        assert_eq!(
            excerpt(
                "application/json",
                br#"{"statusCode":500,"error":"Internal Server Error","message":"relation \"users\" does not exist"}"#
            ),
            "relation \"users\" does not exist"
        );
        assert_eq!(
            excerpt("application/problem+json", br#"{"error":{"code":"E_DB","message":"no such table: carts"}}"#),
            "no such table: carts"
        );
        assert_eq!(excerpt("", br#"{"code":17}"#), r#"{"code":17}"#);
        assert_eq!(
            excerpt("text/plain", b"Internal Server Error\n\n  KeyError: 'DATABASE_URL'\n"),
            "Internal Server Error\nKeyError: 'DATABASE_URL'"
        );
        assert_eq!(excerpt("text/plain", b""), "");
        let long: String = (1..=9).map(|n| format!("line {n}\n")).collect();
        assert_eq!(excerpt("text/plain", long.as_bytes()), "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\n[…]");
        assert_eq!(excerpt("text/plain", "é".repeat(900).as_bytes()).chars().count(), EXCERPT_LINE_CHARS + 1, "a long line is cut");
    }

    fn response(path: &str, status: u16, reason: &str, location: Option<&str>, excerpt: &str) -> Response {
        Response {
            url: format!("http://localhost:3000{path}"),
            status,
            reason: reason.into(),
            location: location.map(str::to_owned),
            excerpt: excerpt.into(),
        }
    }

    #[test]
    fn the_first_page_is_said_in_a_line_and_a_5xx_fails_the_start() {
        assert_eq!(report(&[response("/", 200, "OK", None, "")]), FirstPage::Answered("GET http://localhost:3000/ → 200 OK".into()));
        assert_eq!(report(&[response("/", 204, "", None, "")]), FirstPage::Answered("GET http://localhost:3000/ → 204".into()));
        // An API with no page at `/`: said, not a failure.
        assert_eq!(
            report(&[response("/", 404, "Not Found", None, "Cannot GET /")]),
            FirstPage::Answered("GET http://localhost:3000/ → 404 Not Found (Cannot GET /)".into())
        );
        let hop = [response("/", 302, "Found", Some("/login"), ""), response("/login", 200, "OK", None, "")];
        assert_eq!(
            report(&hop),
            FirstPage::Answered("GET http://localhost:3000/ → 302 Found, to /login; GET http://localhost:3000/login → 200 OK".into())
        );
        let failed =
            report(&[response("/", 500, "Internal Server Error", None, "ReferenceError: db is not defined\nat /app/server.js:7:3")]);
        let FirstPage::Error(reason) = failed else { panic!("{failed:?}") };
        assert_eq!(
            reason.says("It"),
            "It answers on its port with an error: GET http://localhost:3000/ → 500 Internal Server Error\n\
             ReferenceError: db is not defined\n\
             at /app/server.js:7:3"
        );
        assert_eq!(report(&[]), FirstPage::Silent);
    }

    #[test]
    fn only_a_redirect_to_the_same_server_is_followed() {
        let to = |location: &str| same_host_hop(&response("/", 302, "Found", Some(location), ""), 3000);
        assert_eq!(to("/login?next=%2F").as_deref(), Some("/login?next=%2F"));
        assert_eq!(to("app/").as_deref(), Some("/app/"));
        assert_eq!(to("http://localhost:3000/en").as_deref(), Some("/en"));
        assert_eq!(to("http://127.0.0.1:3000/en").as_deref(), Some("/en"));
        assert_eq!(to("http://localhost:4000/"), None, "another server");
        assert_eq!(to("https://localhost:3000/"), None, "TLS");
        assert_eq!(to("https://accounts.example.com/login"), None);
        assert_eq!(same_host_hop(&response("/", 200, "OK", Some("/x"), ""), 3000), None, "no redirect");
    }

    /// Serve `answers` on a loopback port, one connection each, in order:
    /// each reads the request's head, writes its bytes and keeps the
    /// connection open for that long. The port, and the request lines.
    fn serve(answers: Vec<(Vec<u8>, Duration)>) -> (u16, std::sync::mpsc::Receiver<String>) {
        serve_on("127.0.0.1:0", answers).unwrap()
    }

    fn serve_on(address: &str, answers: Vec<(Vec<u8>, Duration)>) -> Option<(u16, std::sync::mpsc::Receiver<String>)> {
        let listener = std::net::TcpListener::bind(address).ok()?;
        Some(serve_listener(listener, answers))
    }

    fn serve_listener(listener: std::net::TcpListener, answers: Vec<(Vec<u8>, Duration)>) -> (u16, std::sync::mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader};
        let port = listener.local_addr().unwrap().port();
        let (asked, requests) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (bytes, hold) in answers {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                let _ = reader.read_line(&mut request);
                while reader.read_line(&mut String::new()).is_ok_and(|read| read > 2) {}
                let _ = asked.send(request.trim().to_owned());
                let _ = stream.write_all(&bytes);
                std::thread::sleep(hold);
            }
        });
        (port, requests)
    }

    /// Reserve `127.0.0.1:port` without calling `listen`, so connections to
    /// IPv4 fail and no concurrent test or process can bind that port while
    /// the returned socket is alive. Returns `None` if IPv4 already answers
    /// or holds `port`.
    fn reserve_ipv4_unlistening(port: u16) -> Option<tokio::net::TcpSocket> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let socket = tokio::net::TcpSocket::new_v4().ok()?;
        socket.bind(addr).ok()?;
        // Binding 127.0.0.1 can still succeed on Windows when another process
        // listens on 0.0.0.0 without SO_EXCLUSIVEADDRUSE; confirm nothing answers.
        if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
            return None;
        }
        Some(socket)
    }

    /// Bind `[::1]:0` on a port where `127.0.0.1` is free and reserved
    /// against concurrent binds. Returns `None` when IPv6 loopback is
    /// unavailable on this host.
    fn bind_ipv6_only() -> Option<(std::net::TcpListener, tokio::net::TcpSocket)> {
        let mut held = Vec::new();
        for _ in 0..64 {
            let listener = std::net::TcpListener::bind("[::1]:0").ok()?;
            let port = listener.local_addr().unwrap().port();
            if let Some(guard) = reserve_ipv4_unlistening(port) {
                return Some((listener, guard));
            }
            held.push(listener);
        }
        panic!("could not find an IPv6 loopback port free on IPv4 after 64 tries");
    }

    fn once(bytes: &[u8]) -> (Vec<u8>, Duration) {
        (bytes.to_vec(), Duration::ZERO)
    }

    fn held(bytes: &[u8], secs: u64) -> (Vec<u8>, Duration) {
        (bytes.to_vec(), Duration::from_secs(secs))
    }

    fn ask(port: u16, working: &mut dyn FnMut() -> bool) -> (FirstPage, Duration) {
        let asked = Instant::now();
        let page = first_page(port, asked + Duration::from_secs(30), working, &|| false);
        (page, asked.elapsed())
    }

    #[test]
    fn the_first_page_is_asked_for_once_and_a_redirect_followed_once() {
        let (port, requests) = serve(vec![
            once(b"HTTP/1.1 302 Found\r\nLocation: /shop\r\nContent-Length: 0\r\n\r\n"),
            once(b"HTTP/1.1 301 Moved Permanently\r\nLocation: /shop/\r\nContent-Length: 0\r\n\r\n"),
        ]);
        let (page, _) = ask(port, &mut || false);
        assert_eq!(
            page,
            FirstPage::Answered(format!(
                "GET http://localhost:{port}/ → 302 Found, to /shop; GET http://localhost:{port}/shop → 301 Moved Permanently, to /shop/"
            ))
        );
        assert_eq!(requests.try_iter().collect::<Vec<_>>(), ["GET / HTTP/1.1", "GET /shop HTTP/1.1"]);
        // A reason and an address as long as the server likes are cut.
        let long = response("/", 302, &"very ".repeat(100), Some(&"/a".repeat(500)), "").line();
        assert!(long.chars().count() < 400 && long.contains("very …, to /a/a") && long.ends_with("/a…"), "{long}");
    }

    /// What isn't HTTP/1 is decided from its bytes, however busy the
    /// service looks (which would keep a silence waited for 20 s).
    #[test]
    fn a_port_that_speaks_something_else_is_left_alone_at_once() {
        let endless_head = format!("HTTP/1.1 200 OK\r\nX-Pad: {}", "a".repeat(MAX_HEAD + 1));
        for (answer, said) in [
            (once(b"-ERR unknown command\r\n"), Ok(FirstPage::NotHttp)),
            (once(b""), Ok(FirstPage::HungUp)),
            (once(&[0x15, 3, 3, 0, 2, 2, 0x46]), Err("it speaks TLS")),
            (once(&[0, 0, 0, 4, 0, 0, 0, 0, 0]), Err("it speaks HTTP/2 only")),
            (held(endless_head.as_bytes(), 15), Ok(FirstPage::NotHttp)),
        ] {
            let (port, _requests) = serve(vec![answer.clone()]);
            let (page, took) = ask(port, &mut || true);
            match said {
                Ok(expected) => assert_eq!(page, expected, "{:?}", &answer.0[..answer.0.len().min(30)]),
                Err(said) => assert!(matches!(&page, FirstPage::Answered(line) if line.starts_with(said)), "{page:?}"),
            }
            assert!(took < PATIENCE / 2, "decided from its bytes, not by waiting ({took:?})");
        }
    }

    /// Silence is given up on a second after the service last worked, and
    /// waited out while it works.
    #[test]
    fn a_silent_port_is_given_up_on_unless_the_service_is_working() {
        let (port, _requests) = serve(vec![held(b"", 3)]);
        let (page, took) = ask(port, &mut || false);
        assert_eq!(page, FirstPage::Silent);
        assert!(took >= SILENCE, "{took:?}");
        // A server compiling its first page: 1.6 s of work, then the page.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(1600));
            let _ = stream
                .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nbuild failed");
        });
        let (page, took) = ask(port, &mut || true);
        let FirstPage::Error(WaitReason::ServesError { status, excerpt, .. }) = page else { panic!("{page:?}") };
        assert_eq!((status, excerpt.as_str()), (500, "build failed"));
        assert!(took >= Duration::from_millis(1600), "{took:?}");
    }

    /// The wait for a busy service's answer ends at the start's deadline,
    /// and when the call is cancelled.
    #[test]
    fn the_wait_for_an_answer_ends_at_the_deadline_and_on_cancel() {
        let (port, _requests) = serve(vec![held(b"", 8), held(b"", 8)]);
        let asked = Instant::now();
        let page = first_page(port, asked + Duration::from_millis(400), &mut || true, &|| false);
        assert_eq!(page, FirstPage::Silent);
        assert!(asked.elapsed() >= Duration::from_millis(400) && asked.elapsed() < PATIENCE / 2, "{:?}", asked.elapsed());
        let asked = Instant::now();
        let page = first_page(port, asked + Duration::from_secs(30), &mut || true, &|| asked.elapsed() >= Duration::from_millis(400));
        assert_eq!(page, FirstPage::Silent);
        assert!(asked.elapsed() >= Duration::from_millis(400) && asked.elapsed() < PATIENCE / 2, "{:?}", asked.elapsed());
    }

    /// A page that works is known by its head: its body, which may never
    /// end (a stream), is not waited for. An error's body is read for
    /// three seconds at most.
    #[test]
    fn a_response_that_never_ends_is_not_waited_for() {
        let (port, _requests) = serve(vec![held(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: 1\n\n", 10)]);
        let (page, took) = ask(port, &mut || false);
        assert_eq!(page, FirstPage::Answered(format!("GET http://localhost:{port}/ → 200 OK")));
        assert!(took < REST, "its head was enough ({took:?})");
        let (port, _requests) = serve(vec![held(b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\n\r\nboom\n", 10)]);
        let (page, took) = ask(port, &mut || false);
        let FirstPage::Error(WaitReason::ServesError { excerpt, .. }) = page else { panic!("{page:?}") };
        assert_eq!(excerpt, "boom");
        assert!(took >= REST && took < Duration::from_secs(9), "{took:?}");
    }

    /// A 502/503/504 while the server comes up is asked for again until
    /// the start's deadline, however long that is; one that stays is the
    /// answer then. A 500 is the answer at once.
    #[test]
    fn a_gateway_error_is_asked_for_again_until_the_deadline() {
        let unavailable = once(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
        // The second 503 comes more than three seconds after the first.
        let slow = (unavailable.0.clone(), Duration::from_millis(3200));
        let (port, requests) = serve(vec![slow, unavailable.clone(), once(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")]);
        let (page, _) = ask(port, &mut || true);
        assert_eq!(page, FirstPage::Answered(format!("GET http://localhost:{port}/ → 200 OK")));
        assert_eq!(requests.try_iter().count(), 3);
        let (port, _requests) = serve(vec![unavailable; 40]);
        let asked = Instant::now();
        let page = first_page(port, asked + Duration::from_millis(1500), &mut || false, &|| false);
        let took = asked.elapsed();
        let FirstPage::Error(WaitReason::ServesError { status, .. }) = page else { panic!("{page:?}") };
        assert_eq!(status, 503);
        assert!(took >= Duration::from_millis(1500) - RETRY * 2 && took < Duration::from_secs(5), "{took:?}");
        let (port, requests) =
            serve(vec![once(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n"), once(b"HTTP/1.1 200 OK\r\n\r\n")]);
        let (page, _) = ask(port, &mut || false);
        assert!(matches!(page, FirstPage::Error(WaitReason::ServesError { status: 500, .. })), "{page:?}");
        assert_eq!(requests.try_iter().count(), 1, "a 500 is not asked for again");
    }

    /// A server that listens on IPv6 only (`localhost` as Node resolves it
    /// on some systems) is asked there.
    #[test]
    fn a_server_on_ipv6_only_is_asked_there() {
        let Some((listener, _ipv4_guard)) = bind_ipv6_only() else {
            eprintln!("no IPv6 loopback here; skipped");
            return;
        };
        let (port, requests) = serve_listener(listener, vec![once(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")]);
        // While `_ipv4_guard` is held, nothing else can bind `127.0.0.1:port`
        // and hijack the IPv4-first connect attempt.
        assert!(reserve_ipv4_unlistening(port).is_none());
        let (page, _) = ask(port, &mut || false);
        assert_eq!(page, FirstPage::Answered(format!("GET http://localhost:{port}/ → 200 OK")));
        assert_eq!(requests.try_iter().collect::<Vec<_>>(), ["GET / HTTP/1.1"]);
    }

    #[test]
    fn reserve_ipv4_unlistening_rejects_an_in_use_port() {
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        assert!(reserve_ipv4_unlistening(port).is_none());
    }

    #[test]
    fn informational_responses_are_skipped_and_a_huge_chunk_size_is_no_panic() {
        let early = b"HTTP/1.1 103 Early Hints\r\nLink: </app.css>; rel=preload\r\n\r\nHTTP/1.1 500 Oops\r\nContent-Length: 4\r\n\r\nboom";
        let parsed = head(early).unwrap();
        assert_eq!((parsed.status, parsed.reason.as_str(), parsed.body(early)), (500, "Oops", b"boom".to_vec()));
        assert_eq!(head(&early[..60]), None, "only the hints so far");
        let chunked = b"HTTP/1.1 500 Oops\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nboom";
        assert_eq!(head(chunked).unwrap().body(chunked), b"boom");
    }
}
