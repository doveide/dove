//! The shared HTTP agent, retry backoff (§2.7) and error classification.
//! Slice 1.
//!
//! Providers send through [`post`], which retries a transient failure once
//! before any byte streamed and otherwise returns a [`Failure`]. The agent
//! loop owns the full §2.7 policy: it
//! classifies a `Done` error with [`classify_error`]`(None, error_message)`,
//! whose `"HTTP <status>: …"` prefix [`Failure::message`] writes, and waits
//! [`retry_delay`] between attempts (or the server's [`retry_after_hint`]).
//! [`failure_kind`] reads the same message as what the request ran into
//! (no connection, a timeout, a rate limit, an answer that broke off), for
//! the log and for what the board and the chat say.

use std::{
    fmt,
    io::Read,
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

use crate::types::{AbortSignal, ErrorClass};

/// `retry.maxRetries` (§2.7).
pub const MAX_RETRIES: u32 = 10;
/// `retry.baseDelayMs`.
pub const BASE_DELAY_MS: u64 = 500;
/// The exponential backoff cap (`min(500·2^(n−1), 8000)`).
pub const BACKOFF_CAP_MS: u64 = 8_000;
/// `retry.maxDelayMs`: the longest wait before one retry. A provider that
/// asks for longer is tried again after this long: limits often lift early.
pub const MAX_DELAY_MS: u64 = 300_000;

/// Idle and first-event watchdog default.
const DEFAULT_STREAM_TIMEOUT_MS: u64 = 300_000;
/// How long opening a connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A provider waits in-process only for short server-requested delays;
/// longer ones go back to the loop, which shows the retry.
const IN_PROVIDER_RETRY_MAX: Duration = Duration::from_secs(10);
/// Error bodies are read up to this size.
const ERROR_BODY_LIMIT: u64 = 64 * 1024;

/// Backoff before retry `attempt` (1-based): `min(500·2^(n−1), 8000)` ms
/// scaled by a uniform jitter in 0.75–1.0.
pub fn retry_delay(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16);
    let base = (BASE_DELAY_MS << exponent).min(BACKOFF_CAP_MS);
    let jitter = rand::random_range(0.75..=1.0);
    Duration::from_millis((base as f64 * jitter) as u64)
}

/// The wait the server asked for, as an error message carries it
/// (`"(retry after 12.5s)"`, written by [`Failure::message`]). It can be
/// hours for a used-up allowance; callers cap what they actually wait
/// ([`MAX_DELAY_MS`]).
pub fn retry_after_hint(error_message: &str) -> Option<Duration> {
    let start = error_message.find("(retry after ")? + "(retry after ".len();
    let rest = &error_message[start..];
    let end = rest.find("s)")?;
    let seconds: f64 = rest[..end].parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds.min(MAX_STATED_WAIT_SECS)))
}

/// A stated wait beyond this (a year) is treated as this.
const MAX_STATED_WAIT_SECS: f64 = 31_536_000.0;

/// The stream watchdogs: `DOVE_STREAM_FIRST_EVENT_TIMEOUT_MS` bounds the
/// wait for response headers, `DOVE_STREAM_IDLE_TIMEOUT_MS` each body read
/// (`0` disables either).
static WATCHDOGS: LazyLock<Watchdogs> = LazyLock::new(|| Watchdogs {
    first_event: env_timeout("DOVE_STREAM_FIRST_EVENT_TIMEOUT_MS"),
    idle: env_timeout("DOVE_STREAM_IDLE_TIMEOUT_MS"),
});

/// One agent for every provider: connection pooling, rustls, and the
/// stream watchdogs.
static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| stream_agent(*WATCHDOGS));

/// How long a stream may stay silent.
#[derive(Clone, Copy)]
struct Watchdogs {
    /// Until the response headers come.
    first_event: Option<Duration>,
    /// Between two reads of the body.
    idle: Option<Duration>,
}

/// An agent with `watchdogs`. Nothing bounds a whole answer: one that
/// thinks for many minutes streams for as long as its bytes keep coming.
fn stream_agent(watchdogs: Watchdogs) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(watchdogs.first_event)
        .timeout_per_read(watchdogs.idle)
        .build()
        .into()
}

/// The shared agent: pooling, rustls and the stream watchdogs.
pub fn agent() -> &'static ureq::Agent {
    &AGENT
}

fn env_timeout(name: &str) -> Option<Duration> {
    let ms = std::env::var(name).ok().and_then(|value| value.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_STREAM_TIMEOUT_MS);
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Why a request produced no stream.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The abort signal fired while connecting or backing off.
    Aborted,
    /// A non-2xx response.
    Http { status: u16, body: String, retry_after: Option<Duration> },
    /// DNS, connect, TLS, timeout or a dropped connection.
    Network(String),
}

impl Failure {
    /// The `error_message` for the final `Done`: `"HTTP 429 (retry after
    /// 3s): rate_limit_error: …"`, `"network error: …"` or `"aborted"`.
    pub fn message(&self) -> String {
        match self {
            Self::Aborted => "aborted".to_owned(),
            Self::Network(detail) => format!("network error: {detail}"),
            Self::Http { status, body, retry_after } => {
                let detail = error_body_detail(body);
                let detail = if detail.is_empty() { "(no body)".to_owned() } else { detail };
                match retry_after {
                    Some(wait) => format!("HTTP {status} (retry after {}s): {detail}", wait.as_secs_f64()),
                    None => format!("HTTP {status}: {detail}"),
                }
            }
        }
    }

    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Aborted => ErrorClass::Fatal,
            Self::Network(_) => ErrorClass::Retryable,
            Self::Http { status, body, .. } => classify_error(Some(*status), body),
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http { status, .. } => Some(*status),
            _ => None,
        }
    }
}

/// The readable part of an error body: `type: message` from the usual
/// `{"error": {...}}` envelopes, else the raw text (trimmed, capped).
pub fn error_body_detail(body: &str) -> String {
    let trimmed = body.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let value = match &value {
            serde_json::Value::Array(items) if !items.is_empty() => &items[0],
            _ => &value,
        };
        let error = value.get("error").unwrap_or(value);
        if let Some(text) = error.as_str() {
            return text.to_owned();
        }
        let message = error.get("message").and_then(|m| m.as_str()).or_else(|| value.get("detail").and_then(|d| d.as_str()));
        let kind = error
            .get("type")
            .and_then(|t| t.as_str())
            .or_else(|| error.get("code").and_then(|c| c.as_str()))
            .or_else(|| error.get("status").and_then(|s| s.as_str()));
        if let Some(message) = message {
            return match kind {
                Some(kind) if !message.contains(kind) => format!("{kind}: {message}"),
                _ => message.to_owned(),
            };
        }
    }
    let mut detail: String = trimmed.chars().take(2_000).collect();
    if detail.len() < trimmed.len() {
        detail.push('…');
    }
    detail
}

/// Sleep `duration` in small steps; `false` when `abort` fired meanwhile.
pub fn sleep_abortable(duration: Duration, abort: &AbortSignal) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if abort.is_aborted() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

/// POST `body` and return the streaming response body of a 2xx answer.
/// A retryable failure (429/5xx/overloaded/network) is retried once, after
/// the server's `retry-after-ms`/`retry-after` when it asks for at most 10s,
/// else after [`retry_delay`]`(1)`.
pub fn post(url: &str, headers: &[(String, String)], body: &[u8], abort: &AbortSignal) -> Result<ureq::Body, Failure> {
    dump_request(body);
    let mut attempt = 0;
    loop {
        if abort.is_aborted() {
            return Err(Failure::Aborted);
        }
        let failure = match send_once(agent(), url, headers, body) {
            Ok(body) => return Ok(body),
            Err(failure) => failure,
        };
        attempt += 1;
        let wait = match &failure {
            Failure::Http { retry_after: Some(wait), .. } => *wait,
            _ => retry_delay(1),
        };
        if attempt > 1 || failure.class() != ErrorClass::Retryable || wait > IN_PROVIDER_RETRY_MAX {
            return Err(failure);
        }
        log::debug!("llm request to {} failed ({}); retrying in {wait:?}", redact_url(url), failure.message());
        if !sleep_abortable(wait, abort) {
            return Err(Failure::Aborted);
        }
    }
}

/// With `DOVE_LLM_DUMP_DIR` set, every request body is also written there
/// as `<unix ms>-<n>.json` (no headers, so no credentials): what was sent,
/// for comparing the cached prefix of two agents.
fn dump_request(body: &[u8]) {
    static SEQUENCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let Some(dir) = std::env::var_os("DOVE_LLM_DUMP_DIR").filter(|dir| !dir.is_empty()) else { return };
    let dir = std::path::PathBuf::from(dir);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis());
    let n = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Err(error) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(format!("{ms}-{n:04}.json")), body)) {
        log::warn!("can't dump the request to {}: {error}", dir.display());
    }
}

fn send_once(agent: &ureq::Agent, url: &str, headers: &[(String, String)], body: &[u8]) -> Result<ureq::Body, Failure> {
    let sent = Instant::now();
    let mut request = agent.post(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.send(body).map_err(|error| Failure::Network(error.to_string()))?;
    let status = response.status().as_u16();
    log::debug!("llm request to {} ({} bytes): HTTP {status} headers after {} ms", redact_url(url), body.len(), sent.elapsed().as_millis());
    if (200..300).contains(&status) {
        return Ok(response.into_body());
    }
    let retry_after = parse_retry_after(response.headers());
    let mut text = String::new();
    let _ = response.into_body().into_reader().take(ERROR_BODY_LIMIT).read_to_string(&mut text);
    Err(Failure::Http { status, body: text, retry_after })
}

/// `retry-after-ms` (milliseconds) wins over `retry-after` (seconds).
fn parse_retry_after(headers: &ureq::http::HeaderMap) -> Option<Duration> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).map(str::trim);
    let parsed = header("retry-after-ms")
        .and_then(|ms| ms.parse::<f64>().ok())
        .map(|ms| ms / 1000.0)
        .or_else(|| header("retry-after").and_then(|seconds| seconds.parse::<f64>().ok()))?;
    (parsed.is_finite() && parsed >= 0.0).then(|| Duration::from_secs_f64(parsed.min(MAX_STATED_WAIT_SECS)))
}

/// Strip the query string (Gemini keys never ride there, but proxies may).
fn redact_url(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// What a failed response means: `status` is `None` for network errors
/// and streams that ended early. With `None`, a leading `"HTTP <status>"`
/// in `body` (the [`Failure::message`] format every provider's `Done`
/// error uses) supplies the status.
pub fn classify_error(status: Option<u16>, body: &str) -> ErrorClass {
    let status = status.or_else(|| status_prefix(body));
    let text = body.to_lowercase();
    let usage_limit = matches!(status, Some(402 | 429));
    // A client error a smaller image fixes, unlike any other 4xx.
    let fixable = !matches!(status, Some(401 | 403 | 408 | 409 | 425 | 429 | 500..=599));
    if fixable && is_image_too_large_text(&text) {
        return ErrorClass::ImageTooLarge { limit: image_pixel_limit(&text) };
    }
    if !usage_limit && (is_overflow_text(&text) || status == Some(413)) {
        return ErrorClass::Overflow;
    }
    if is_thinking_signature_text(&text) {
        return ErrorClass::Fatal;
    }
    match status {
        Some(401 | 403) => return ErrorClass::Auth,
        Some(408 | 409 | 425 | 429 | 500..=599) => return ErrorClass::Retryable,
        // A deterministic client error replays identically, whatever its text says.
        Some(400..=499) => return ErrorClass::Fatal,
        _ => {}
    }
    if TRANSIENT_PATTERNS.iter().any(|pattern| text.contains(pattern)) {
        return ErrorClass::Retryable;
    }
    if text.contains("unauthorized") || text.contains("invalid api key") || text.contains("invalid x-api-key") {
        return ErrorClass::Auth;
    }
    ErrorClass::Fatal
}

fn status_prefix(message: &str) -> Option<u16> {
    let rest = message.trim_start().strip_prefix("HTTP ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (digits.len() == 3).then(|| digits.parse().ok()).flatten()
}

/// What a failed request ran into, read from its error message: what the
/// log, the board and the chat say rather than one "can't reach".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// No connection: the name didn't resolve, the connection was refused
    /// or didn't open, TLS failed.
    Connect,
    /// The provider went quiet: no response headers, or no byte of the
    /// answer, for this long (when dove's own watchdog fired).
    TimedOut(Option<Duration>),
    /// A 429, or the provider saying to slow down.
    RateLimited,
    /// The provider is overloaded (529, "overloaded", "at capacity").
    Busy,
    /// Another HTTP error status.
    Http(u16),
    /// The answer broke off while it streamed: the provider's stream
    /// error, or the stream ending or dropping before it finished.
    Cut,
    /// The model looped and the reply was cut short ([`crate::is_loop_error`]).
    Loop,
    /// Anything else.
    Other,
}

impl FailureKind {
    /// What it ran into in a sentence, its provider named: "can't reach
    /// Venice", "Venice timed out after 300 s", "the answer from Venice
    /// broke off". A pause gives it as its reason ("Paused: …").
    pub fn phrase(self, provider: &str) -> String {
        match self {
            Self::Connect => format!("can't reach {provider}"),
            Self::TimedOut(_) => format!("{provider} {self}"),
            Self::RateLimited => format!("rate limited by {provider}"),
            Self::Busy => format!("{provider} is busy"),
            Self::Http(status) => format!("{provider} answered HTTP {status}"),
            Self::Cut => format!("the answer from {provider} broke off"),
            Self::Loop => "the model repeated itself".to_owned(),
            Self::Other => format!("{provider} didn't answer"),
        }
    }

    /// The title the board's banner and the chat give it while it is
    /// retried: "Can't reach Venice", "Venice timed out after 300 s", "The
    /// answer from Venice broke off".
    pub fn headline(self, provider: &str) -> String {
        capitalized(&self.phrase(provider))
    }

    /// The title once all `tries` failed: "Couldn't reach Venice after 10
    /// tries", "The answer from Venice broke off 10 times", "Venice timed
    /// out after 300 s, 10 tries", "Rate limited by Venice, 10 tries".
    pub fn gave_up(self, provider: &str, tries: u32) -> String {
        let (times, tried) =
            if tries == 1 { ("once".to_owned(), "1 try".to_owned()) } else { (format!("{tries} times"), format!("{tries} tries")) };
        capitalized(&match self {
            Self::Connect => format!("couldn't reach {provider} after {tried}"),
            Self::Cut | Self::Loop => format!("{} {times}", self.phrase(provider)),
            Self::Other => format!("{provider} didn't answer after {tried}"),
            Self::TimedOut(_) | Self::RateLimited | Self::Busy | Self::Http(_) => format!("{}, {tried}", self.phrase(provider)),
        })
    }

    /// The provider `phrase` names when it is this kind's [`Self::phrase`]
    /// ("Venice" of "the answer from Venice broke off"); `None` when it
    /// says something else.
    pub fn provider_in(self, phrase: &str) -> Option<&str> {
        const SLOT: &str = "\u{1}";
        let template = self.phrase(SLOT);
        let (before, after) = template.split_once(SLOT)?;
        phrase.strip_prefix(before)?.strip_suffix(after).filter(|provider| !provider.is_empty())
    }
}

/// "Venice" of "venice", "The answer" of "the answer".
fn capitalized(line: &str) -> String {
    let mut chars = line.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// "can't connect", "timed out after 300 s", "rate limited", "HTTP 503",
/// "answer broke off".
impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect => f.write_str("can't connect"),
            Self::TimedOut(Some(after)) => write!(f, "timed out after {}", seconds(*after)),
            Self::TimedOut(None) => f.write_str("timed out"),
            Self::RateLimited => f.write_str("rate limited"),
            Self::Busy => f.write_str("provider busy"),
            Self::Http(status) => write!(f, "HTTP {status}"),
            Self::Cut => f.write_str("answer broke off"),
            Self::Loop => f.write_str("model looped"),
            Self::Other => f.write_str("request failed"),
        }
    }
}

/// "300 s", "1.5 s", "200 ms".
fn seconds(duration: Duration) -> String {
    match duration.as_millis() {
        ms if ms < 1_000 => format!("{ms} ms"),
        ms if ms % 1_000 == 0 => format!("{} s", ms / 1_000),
        _ => format!("{:.1} s", duration.as_secs_f64()),
    }
}

/// What the request whose `Done` error is `error` ran into (the message
/// may go on, as a retry's notice does: "… Retrying in 1 s").
pub fn failure_kind(error: &str) -> FailureKind {
    if crate::is_loop_error(error) {
        return FailureKind::Loop;
    }
    let status = status_prefix(error);
    let text = error.to_lowercase();
    let says = |patterns: &[&str]| patterns.iter().any(|pattern| text.contains(pattern));
    if status == Some(429) || says(&["rate limit", "rate_limit", "ratelimit", "too many requests"]) {
        return FailureKind::RateLimited;
    }
    if status == Some(529) || says(&["overloaded", "no capacity", "at capacity", "over capacity", "high demand"]) {
        return FailureKind::Busy;
    }
    if let Some(status) = status {
        return FailureKind::Http(status);
    }
    // The watchdogs of the shared agent, as ureq names them.
    if text.contains("timeout: per read") {
        return FailureKind::TimedOut(WATCHDOGS.idle);
    }
    if text.contains("timeout: receive response") {
        return FailureKind::TimedOut(WATCHDOGS.first_event);
    }
    if says(CONNECT_PATTERNS) {
        return FailureKind::Connect;
    }
    if says(&["timed out", "timeout"]) {
        return FailureKind::TimedOut(None);
    }
    if says(CUT_PATTERNS) {
        return FailureKind::Cut;
    }
    FailureKind::Other
}

/// Whether the request whose `Done` error is `error` ended because the
/// model, or its provider's content filter, declined it. Sent again it
/// ends the same way.
pub fn is_refusal(error: &str) -> bool {
    let text = error.to_lowercase();
    REFUSAL_PATTERNS.iter().any(|pattern| text.contains(pattern))
}

/// How the providers name a declined reply, as lowercase substrings.
const REFUSAL_PATTERNS: &[&str] =
    &["stop_reason: refusal", "stop_reason: sensitive", "content_filter", "finish reason: safety", "finish reason: prohibited_content"];

/// A connection that didn't open, as lowercase substrings.
const CONNECT_PATTERNS: &[&str] = &[
    "timeout: connect",
    "timeout: resolve",
    "host not found",
    "dns",
    "failed to lookup",
    "no such host",
    "name or service not known",
    "nodename nor servname",
    "network is unreachable",
    "network unreachable",
    "connection refused",
    "actively refused",
    "connection failed",
    "proxy failed",
    "rustls",
    "certificate",
];

/// An answer that broke off while it streamed, as lowercase substrings.
const CUT_PATTERNS: &[&str] = &[
    "stream error",
    "stream failed",
    "stream_incomplete",
    "incomplete-stream",
    "ended before",
    "ended without",
    "stream closed before",
    "connection reset",
    "connection closed",
    "connection aborted",
    "broken pipe",
    "unexpected eof",
];

/// Context-overflow evidence in an error message, as lowercase substrings.
const OVERFLOW_PATTERNS: &[&str] = &[
    "prompt is too long",
    "input is too long for requested model",
    "exceeds the context window",
    "maximum prompt length is",
    "reduce the length of the messages",
    "maximum context length is",
    "exceeds the available context size",
    "greater than the context length",
    "context window exceeds limit",
    "exceeded model token limit",
    "context_length_exceeded",
    "context length exceeded",
    "too many tokens",
    "token limit exceeded",
    "model_context_window_exceeded",
    "prompt filled the context window",
    "request_too_large",
];

fn is_overflow_text(text: &str) -> bool {
    if OVERFLOW_PATTERNS.iter().any(|pattern| text.contains(pattern)) {
        return true;
    }
    // Gemini: "The input token count (N) exceeds the maximum number of tokens allowed (M)."
    if let Some(at) = text.find("input token count") {
        return text[at..].contains("exceeds the maximum");
    }
    ["context window", "context length", "context size"]
        .iter()
        .any(|context| text.contains(context) && ["exceeded", "overflow", "too small"].iter().any(|word| text.contains(word)))
}

/// A provider's refusal of an image as too large, as lowercase substrings.
const IMAGE_TOO_LARGE_PATTERNS: &[&str] = &[
    // Anthropic: "At least one of the image dimensions exceed max allowed size …".
    "image dimensions exceed",
    "image dimension exceeds",
    // Anthropic and Bedrock: "image exceeds 5 MB maximum"; "The provided image exceeds …".
    "image exceeds",
    "image size exceeds",
    "image too large",
    "image is too large",
    "image_too_large",
];

fn is_image_too_large_text(text: &str) -> bool {
    IMAGE_TOO_LARGE_PATTERNS.iter().any(|pattern| text.contains(pattern)) || (text.contains("image.source") && text.contains("exceed"))
}

/// The pixel limit an image refusal states: the number before its last
/// "pixels" or "px" ("… max allowed size for many-image requests: 3000 pixels").
fn image_pixel_limit(text: &str) -> Option<u32> {
    let at = ["pixel", "px"].iter().filter_map(|unit| text.rfind(unit)).max()?;
    let before = text[..at].trim_end();
    let digits = before.trim_end_matches(|c: char| c.is_ascii_digit());
    before[digits.len()..].parse().ok().filter(|&limit| limit > 0)
}

/// Anthropic's 400 on a mutated thinking block: a retry replays it unchanged.
fn is_thinking_signature_text(text: &str) -> bool {
    (text.contains("signature") && text.contains("thinking") && (text.contains("invalid") || text.contains("required")))
        && !text.contains("compaction_")
}

/// Transient transport errors, as lowercase substrings.
const TRANSIENT_PATTERNS: &[&str] = &[
    "overloaded",
    "rate limit",
    "rate_limit",
    "ratelimit",
    "usage limit",
    "too many requests",
    "no capacity",
    "at capacity",
    "over capacity",
    "high demand",
    "service unavailable",
    "temporarily unavailable",
    "temporary unavailable",
    "server error",
    "server_error",
    "internal error",
    "internal_error",
    "retry your request",
    "provider returned error",
    "network error",
    "network_error",
    "connection error",
    "connection refused",
    "connection reset",
    "connection closed",
    "broken pipe",
    "socket",
    "timed out",
    "timeout",
    "stream_incomplete",
    "incomplete-stream",
    "ended without",
    "stream closed before",
    "unexpected eof",
    "upstream connect",
    "fetch failed",
    // A reply the thinking-loop guard or the server cut short as a loop: resampled.
    "stream stall",
    "repetition stop",
];

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    use super::*;
    use crate::sse::SseReader;

    /// Answers one request on a loopback port: its headers after `wait`,
    /// then `events` SSE events, `gap` before each, then holds the
    /// connection `linger` before it ends the stream. Returns the URL.
    fn serve_slowly(wait: Duration, events: usize, gap: Duration, linger: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            thread::sleep(wait);
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            for n in 0..events {
                thread::sleep(gap);
                let event = format!("data: {{\"n\":{n}}}\n\n");
                if stream.write_all(format!("{:x}\r\n{event}\r\n", event.len()).as_bytes()).is_err() {
                    return;
                }
            }
            thread::sleep(linger);
            let _ = stream.write_all(b"0\r\n\r\n");
        });
        format!("http://{address}/v1/chat/completions")
    }

    #[test]
    fn a_long_answer_streams_for_as_long_as_its_bytes_keep_coming() {
        // Each read may wait half a second; the answer takes three times
        // as long, a part every 100 ms.
        let agent = stream_agent(Watchdogs { first_event: Some(Duration::from_millis(500)), idle: Some(Duration::from_millis(500)) });
        let url = serve_slowly(Duration::ZERO, 15, Duration::from_millis(100), Duration::ZERO);
        let started = Instant::now();
        let body = send_once(&agent, &url, &[], b"{}").unwrap();
        let events = SseReader::new(body.into_reader()).collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(events.len(), 15);
        assert!(started.elapsed() > Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn a_provider_gone_quiet_times_out_and_says_so() {
        // No headers within the first-event watchdog.
        let agent = stream_agent(Watchdogs { first_event: Some(Duration::from_millis(300)), idle: Some(Duration::from_secs(5)) });
        let url = serve_slowly(Duration::from_secs(3), 0, Duration::ZERO, Duration::ZERO);
        let failure = send_once(&agent, &url, &[], b"{}").unwrap_err();
        assert_eq!(failure_kind(&failure.message()), FailureKind::TimedOut(WATCHDOGS.first_event), "{failure:?}");
        // An answer that stops coming, read as the providers read it.
        let agent = stream_agent(Watchdogs { first_event: Some(Duration::from_secs(5)), idle: Some(Duration::from_millis(300)) });
        let url = serve_slowly(Duration::ZERO, 1, Duration::ZERO, Duration::from_secs(3));
        let mut events = SseReader::new(send_once(&agent, &url, &[], b"{}").unwrap().into_reader());
        assert!(events.next().unwrap().is_ok());
        let error = format!("network error: {}", events.next().unwrap().unwrap_err());
        assert_eq!(failure_kind(&error), FailureKind::TimedOut(WATCHDOGS.idle), "{error}");
    }

    #[test]
    fn a_failure_says_what_it_ran_into() {
        use FailureKind::*;
        // Venice ending a five-minute answer (#291): not a lost connection.
        let cut = "OpenAI-compatible stream error: server_error: stream failed: the response ended before it completed; retry the request";
        assert_eq!(failure_kind(cut), Cut);
        assert_eq!(failure_kind(&format!("{cut}. Retrying in 1 s (attempt 1 of 10).")), Cut, "a retry's notice reads the same");
        assert_eq!(failure_kind("stream_incomplete: stream closed before a finish_reason was received"), Cut);
        assert_eq!(failure_kind("network error: io: Connection reset by peer (os error 54)"), Cut);
        assert_eq!(failure_kind("network error: host not found"), Connect);
        assert_eq!(failure_kind("network error: io: Connection refused (os error 61)"), Connect);
        assert_eq!(failure_kind("network error: timeout: connect"), Connect);
        assert_eq!(failure_kind("error sending request: dns error: failed to lookup address"), Connect);
        assert_eq!(failure_kind("network error: timeout: per read"), TimedOut(WATCHDOGS.idle));
        assert_eq!(failure_kind("network error: timeout: receive response"), TimedOut(WATCHDOGS.first_event));
        assert_eq!(failure_kind("network error: io: Operation timed out (os error 60)"), TimedOut(None));
        assert_eq!(failure_kind("HTTP 429 (retry after 2.5s): rate_limit_error: Slow down"), RateLimited);
        assert_eq!(failure_kind("HTTP 529: overloaded_error: Overloaded"), Busy);
        assert_eq!(failure_kind("Anthropic stream error: overloaded_error: Overloaded"), Busy);
        assert_eq!(failure_kind("HTTP 503: upstream connect error"), Http(503));
        assert_eq!(
            failure_kind("Thinking loop detected: the model repeated near-identical content (x). Treating as a stream stall and retrying."),
            Loop
        );
        assert_eq!(failure_kind("refusal"), Other);
        for declined in [
            "Anthropic stop_reason: refusal",
            "Provider finish_reason: content_filter",
            "Response filtered by Amazon Bedrock content filters (stop reason: content_filtered).",
            "Generation failed with finish reason: SAFETY",
        ] {
            assert!(is_refusal(declined), "{declined}");
        }
        assert!(!is_refusal("connection refused") && !is_refusal("401: invalid api key"));
        // What the log and the card say, and the banner's title.
        assert_eq!(TimedOut(Some(Duration::from_secs(300))).to_string(), "timed out after 300 s");
        assert_eq!(TimedOut(Some(Duration::from_millis(1_500))).to_string(), "timed out after 1.5 s");
        assert_eq!(Http(503).to_string(), "HTTP 503");
        assert_eq!(Cut.headline("Venice"), "The answer from Venice broke off");
        assert_eq!(Connect.headline("Venice"), "Can't reach Venice");
        assert_eq!(TimedOut(Some(Duration::from_secs(300))).headline("Venice"), "Venice timed out after 300 s");
        assert_eq!(RateLimited.headline("Venice"), "Rate limited by Venice");
        assert_eq!(Busy.headline("the AI provider"), "The AI provider is busy");
    }

    #[test]
    fn once_every_try_failed_the_title_says_what_and_how_often() {
        use FailureKind::*;
        let after = TimedOut(Some(Duration::from_secs(300)));
        assert_eq!(Connect.gave_up("Venice", 10), "Couldn't reach Venice after 10 tries");
        assert_eq!(Cut.gave_up("Venice", 10), "The answer from Venice broke off 10 times");
        assert_eq!(after.gave_up("Venice", 10), "Venice timed out after 300 s, 10 tries");
        assert_eq!(TimedOut(None).gave_up("Venice", 10), "Venice timed out, 10 tries");
        assert_eq!(RateLimited.gave_up("Venice", 10), "Rate limited by Venice, 10 tries");
        assert_eq!(Busy.gave_up("Venice", 10), "Venice is busy, 10 tries");
        assert_eq!(Http(503).gave_up("Venice", 10), "Venice answered HTTP 503, 10 tries");
        assert_eq!(Loop.gave_up("Venice", 10), "The model repeated itself 10 times");
        assert_eq!(Other.gave_up("the model's provider", 10), "The model's provider didn't answer after 10 tries");
        assert_eq!(Cut.gave_up("Venice", 1), "The answer from Venice broke off once");
        assert_eq!(Connect.gave_up("Venice", 1), "Couldn't reach Venice after 1 try");
        // A pause's reason names its provider where the kind puts it.
        assert_eq!(Cut.phrase("Venice"), "the answer from Venice broke off");
        assert_eq!(Cut.provider_in("the answer from Venice broke off"), Some("Venice"));
        assert_eq!(after.provider_in("Venice timed out after 300 s"), Some("Venice"));
        assert_eq!(Connect.provider_in("can't reach Fake"), Some("Fake"));
        assert_eq!(Connect.provider_in("the answer from Venice broke off"), None);
        assert_eq!(Cut.provider_in("Venice key not valid"), None);
        assert_eq!(Loop.provider_in("the model repeated itself"), None);
    }

    #[test]
    fn classifies_status_and_text() {
        use ErrorClass::*;
        assert_eq!(classify_error(Some(429), "{}"), Retryable);
        assert_eq!(classify_error(Some(529), "overloaded_error"), Retryable);
        assert_eq!(classify_error(Some(503), ""), Retryable);
        assert_eq!(classify_error(Some(401), "invalid x-api-key"), Auth);
        assert_eq!(classify_error(Some(403), "forbidden"), Auth);
        assert_eq!(classify_error(Some(400), "prompt is too long: 210000 tokens > 200000 maximum"), Overflow);
        assert_eq!(classify_error(Some(400), "This model's maximum context length is 128000 tokens"), Overflow);
        assert_eq!(classify_error(Some(413), ""), Overflow);
        assert_eq!(classify_error(Some(429), "Too many tokens, please wait"), Retryable);
        assert_eq!(classify_error(Some(400), "messages.1.content.0: Invalid `signature` in `thinking` block"), Fatal);
        assert_eq!(classify_error(Some(400), "timeout parameter invalid"), Fatal);
        assert_eq!(classify_error(None, "network error: connection reset by peer"), Retryable);
        assert_eq!(classify_error(None, "Provider finish_reason: network_error"), Retryable);
        assert_eq!(classify_error(Some(400), "network_error"), Fatal);
        assert_eq!(classify_error(None, "stream_incomplete: ended before message_stop"), Retryable);
        assert_eq!(classify_error(None, "HTTP 503: upstream"), Retryable);
        assert_eq!(classify_error(None, "HTTP 401: invalid token"), Auth);
        assert_eq!(classify_error(None, "HTTP 400: tools.0: bad schema"), Fatal);
        assert_eq!(classify_error(None, "The input token count (1200000) exceeds the maximum number of tokens allowed"), Overflow);
        assert_eq!(classify_error(None, "refusal"), Fatal);
    }

    #[test]
    fn an_image_too_large_is_told_from_other_client_errors() {
        use ErrorClass::*;
        let anthropic = "HTTP 400: invalid_request_error: messages.82.content.0.image.source.base64.data: At least one of the image dimensions exceed max allowed size for many-image requests: 3000 pixels";
        assert_eq!(classify_error(None, anthropic), ImageTooLarge { limit: Some(3000) });
        let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.3.content.1.image.source.base64.data: At least one of the image dimensions exceed max allowed size: 8000 pixels"}}"#;
        assert_eq!(classify_error(Some(400), body), ImageTooLarge { limit: Some(8000) });
        // Bedrock passes Claude's refusal on as a ValidationException; a byte limit states no pixels.
        let bedrock = "HTTP 400: ValidationException: messages.0.content.1.image.source.base64: image exceeds 5 MB maximum: 7340032 bytes > 5242880 bytes";
        assert_eq!(classify_error(None, bedrock), ImageTooLarge { limit: None });
        let nova = "HTTP 400: ValidationException: The provided image exceeds the maximum allowed dimensions of 8000px";
        assert_eq!(classify_error(None, nova), ImageTooLarge { limit: Some(8000) });
        let openai = "HTTP 400: invalid_request_error: Image too large: the image is 9000x9000 pixels, the most allowed is 8192 pixels";
        assert_eq!(classify_error(None, openai), ImageTooLarge { limit: Some(8192) });
        // A rate limit or a server error that mentions an image is still one.
        assert_eq!(classify_error(Some(429), "image too large requests are rate limited"), Retryable);
        assert_eq!(classify_error(Some(500), "image exceeds"), Retryable);
        assert_eq!(classify_error(None, "HTTP 400: messages.2.content.0.image.source.base64: invalid base64"), Fatal);
    }

    #[test]
    fn backoff_follows_the_retry_policy() {
        for (attempt, base) in [(1, 500), (2, 1000), (3, 2000), (4, 4000), (5, 8000), (9, 8000)] {
            let delay = retry_delay(attempt).as_millis() as u64;
            assert!(delay >= base * 3 / 4 && delay <= base, "attempt {attempt}: {delay}ms");
        }
    }

    #[test]
    fn failure_messages_round_trip_through_classification() {
        let failure = Failure::Http {
            status: 429,
            body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"Slow down"}}"#.into(),
            retry_after: Some(Duration::from_millis(2500)),
        };
        let message = failure.message();
        assert_eq!(message, "HTTP 429 (retry after 2.5s): rate_limit_error: Slow down");
        assert_eq!(classify_error(None, &message), ErrorClass::Retryable);
        assert_eq!(retry_after_hint(&message), Some(Duration::from_millis(2500)));
        assert_eq!(retry_after_hint("HTTP 500: x"), None);
        // A used-up allowance states days; the caller decides how long to really wait.
        let days = Failure::Http { status: 429, body: String::new(), retry_after: Some(Duration::from_secs(297_770)) }.message();
        assert_eq!(retry_after_hint(&days), Some(Duration::from_secs(297_770)));
        assert_eq!(error_body_detail(r#"[{"error":{"code":400,"message":"bad","status":"INVALID_ARGUMENT"}}]"#), "INVALID_ARGUMENT: bad");
        assert_eq!(error_body_detail(r#"{"detail":"Unsupported parameter: temperature"}"#), "Unsupported parameter: temperature");
    }

    #[test]
    fn abortable_sleep_stops_early() {
        let abort = AbortSignal::default();
        abort.abort();
        let started = Instant::now();
        assert!(!sleep_abortable(Duration::from_secs(5), &abort));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
