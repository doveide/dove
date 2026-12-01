//! Connect-protocol framing and Cursor's error envelopes.
//!
//! A Connect stream is a sequence of envelopes: one flag byte, a 4-byte
//! big-endian payload length, the payload. Flag `0x02` marks the final
//! envelope, whose payload is a JSON trailer (`{"error": {...}}` on failure).

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};

use super::proto::Msg;
use crate::types::Json;

/// Payload compressed with the negotiated encoding (never requested).
pub(crate) const COMPRESSED_FLAG: u8 = 0x01;
/// Payload is the end-of-stream JSON trailer.
pub(crate) const END_STREAM_FLAG: u8 = 0x02;
const HEADER_BYTES: usize = 5;

/// One message as a Connect envelope.
pub(crate) fn frame(payload: &[u8], flags: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_BYTES + payload.len());
    out.push(flags);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// The payload of exactly one unflagged envelope (what a fake server reads
/// from RunSSE's request body); `None` when `bytes` is anything else.
#[cfg(test)]
pub(crate) fn single_message(bytes: &[u8]) -> Option<&[u8]> {
    let length = u32::from_be_bytes(bytes.get(1..5)?.try_into().ok()?) as usize;
    (bytes.len() == HEADER_BYTES + length && bytes[0] & END_STREAM_FLAG == 0).then(|| &bytes[HEADER_BYTES..])
}

/// One decoded envelope.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Frame {
    pub flags: u8,
    pub payload: Vec<u8>,
}

/// Incremental envelope decoder: feed chunks, take whole frames.
#[derive(Default)]
pub(crate) struct FrameDecoder {
    buffer: Vec<u8>,
    start: usize,
}

impl FrameDecoder {
    pub fn push(&mut self, chunk: &[u8]) {
        if self.start > 0 && self.start == self.buffer.len() {
            self.buffer.clear();
            self.start = 0;
        }
        self.buffer.extend_from_slice(chunk);
    }

    /// The payload length the next frame's header declares, once the header
    /// has arrived (lets a reader refuse a frame before buffering it).
    pub fn next_len(&self) -> Option<usize> {
        let pending = self.buffer.get(self.start..self.start + HEADER_BYTES)?;
        Some(u32::from_be_bytes([pending[1], pending[2], pending[3], pending[4]]) as usize)
    }

    /// The next complete frame, if one has fully arrived.
    pub fn next_frame(&mut self) -> Option<Frame> {
        let pending = &self.buffer[self.start..];
        if pending.len() < HEADER_BYTES {
            return None;
        }
        let length = u32::from_be_bytes([pending[1], pending[2], pending[3], pending[4]]) as usize;
        if pending.len() < HEADER_BYTES + length {
            return None;
        }
        let frame = Frame { flags: pending[0], payload: pending[HEADER_BYTES..HEADER_BYTES + length].to_vec() };
        self.start += HEADER_BYTES + length;
        if self.start > 64 * 1024 && self.start * 2 > self.buffer.len() {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        Some(frame)
    }

    /// Bytes received that do not yet form a frame.
    #[cfg(test)]
    pub fn pending(&self) -> usize {
        self.buffer.len() - self.start
    }
}

/// The first message of a unary Connect response body: a framed body's
/// first data envelope, else the body itself.
pub(crate) fn unary_body(payload: &[u8]) -> &[u8] {
    let mut offset = 0;
    while offset + HEADER_BYTES <= payload.len() {
        let flags = payload[offset];
        let length = u32::from_be_bytes([
            payload[offset + 1],
            payload[offset + 2],
            payload[offset + 3],
            payload[offset + 4],
        ]) as usize;
        let end = offset + HEADER_BYTES + length;
        if end > payload.len() || flags & COMPRESSED_FLAG != 0 {
            return payload;
        }
        if flags & END_STREAM_FLAG == 0 {
            return &payload[offset + HEADER_BYTES..end];
        }
        offset = end;
    }
    payload
}

// ----- errors ----------------------------------------------------------------

/// `aiserver.v1.ErrorDetails.Error` names.
fn error_name(code: u64) -> Option<&'static str> {
    Some(match code {
        0 => "UNSPECIFIED",
        1 => "BAD_API_KEY",
        2 => "NOT_LOGGED_IN",
        3 => "INVALID_AUTH_ID",
        4 => "NOT_HIGH_ENOUGH_PERMISSIONS",
        5 => "BAD_MODEL_NAME",
        6 => "USER_NOT_FOUND",
        7 => "FREE_USER_RATE_LIMIT_EXCEEDED",
        8 => "PRO_USER_RATE_LIMIT_EXCEEDED",
        9 => "FREE_USER_USAGE_LIMIT",
        10 => "PRO_USER_USAGE_LIMIT",
        11 => "AUTH_TOKEN_NOT_FOUND",
        12 => "AUTH_TOKEN_EXPIRED",
        13 => "OPENAI",
        14 => "OPENAI_RATE_LIMIT_EXCEEDED",
        18 => "AGENT_REQUIRES_LOGIN",
        20 => "MAX_TOKENS",
        21 => "USER_ABORTED_REQUEST",
        22 => "GENERIC_RATE_LIMIT_EXCEEDED",
        23 => "PRO_USER_ONLY",
        25 => "TIMEOUT",
        28 => "GPT_4_VISION_PREVIEW_RATE_LIMIT",
        29 => "CUSTOM_MESSAGE",
        30 => "OUTDATED_CLIENT",
        31 => "CLAUDE_IMAGE_TOO_LARGE",
        33 => "FILE_NOT_FOUND",
        34 => "API_KEY_RATE_LIMIT",
        35 => "DEBOUNCED",
        36 => "BAD_REQUEST",
        37 => "REPOSITORY_SERVICE_REPOSITORY_IS_NOT_INITIALIZED",
        38 => "UNAUTHORIZED",
        39 => "NOT_FOUND",
        40 => "DEPRECATED",
        41 => "RESOURCE_EXHAUSTED",
        42 => "BAD_USER_API_KEY",
        43 => "CONVERSATION_TOO_LONG",
        44 => "USAGE_PRICING_REQUIRED",
        45 => "USAGE_PRICING_REQUIRED_CHANGEABLE",
        46 => "GITHUB_NO_USER_CREDENTIALS",
        47 => "GITHUB_USER_NO_ACCESS",
        48 => "GITHUB_APP_NO_ACCESS",
        49 => "GITHUB_MULTIPLE_OWNERS",
        50 => "RATE_LIMITED",
        51 => "RATE_LIMITED_CHANGEABLE",
        52 => "CUSTOM",
        53 => "HOOKS_BLOCKED",
        54 => "SUSPICIOUS_USAGE_BLOCKED",
        55 => "EXTENSION_HOST_TIMEOUT",
        56 => "NETWORK_ERROR",
        57 => "PROVIDER_ERROR",
        58 => "MODEL_BLOCKED",
        59 => "INTERNAL",
        60 => "MAX_MODE_REQUIRED",
        61 => "MODEL_NO_LONGER_SUPPORTED",
        62 => "PRICING_WARNING",
        63 => "SLOW_POOL",
        64 => "UNSUPPORTED_REGION",
        65 => "ACCOUNT_CLOSED",
        _ => return None,
    })
}

/// HTTP status each structured error stands for.
fn error_status(code: u64) -> Option<u16> {
    Some(match code {
        1 | 2 | 3 | 11 | 12 | 18 | 38 | 42 | 65 => 401,
        4 | 23 | 46 | 47 | 48 | 49 | 54 | 58 | 64 => 403,
        5 | 6 | 33 | 39 | 61 => 404,
        7 | 8 | 9 | 10 | 14 | 22 | 28 | 34 | 35 | 41 | 44 | 45 | 50 | 51 => 429,
        20 | 43 => 413,
        _ => return None,
    })
}

/// Codes Cursor retries unless the detail says otherwise.
const RETRYABLE_CODES: [u64; 7] = [13, 25, 55, 56, 57, 59, 63];

/// A failed Cursor stream, as dove reports it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CursorError {
    /// The HTTP status the failure stands for; `None` when unknown.
    pub status: Option<u16>,
    /// `BAD_MODEL_NAME`, `PROVIDER_ERROR`, ... for structured errors.
    pub code: Option<&'static str>,
    /// The user abort Cursor itself reported (`USER_ABORTED_REQUEST`).
    pub aborted: bool,
    pub message: String,
}

impl CursorError {
    /// The `Done` error text: `"HTTP <status>: …"` when the status is known,
    /// so [`crate::classify_error`] classifies it.
    pub fn render(&self) -> String {
        match self.status {
            Some(status) => format!("HTTP {status}: {}", self.message),
            None => self.message.clone(),
        }
    }
}

/// The error an end-stream trailer carries; `None` for a clean end.
pub(crate) fn end_stream_error(payload: &[u8]) -> Option<CursorError> {
    let Ok(trailer) = serde_json::from_slice::<Json>(payload) else {
        return Some(CursorError {
            status: None,
            code: None,
            aborted: false,
            message: "Failed to parse Connect end stream".to_owned(),
        });
    };
    let error = trailer.get("error").filter(|error| error.is_object())?;
    Some(classify_connect_error(error))
}

/// A Connect error object (`{code, message, details}`): Cursor's structured
/// `aiserver.v1.ErrorDetails` when one decodes, else the Connect code.
pub(crate) fn classify_connect_error(error: &Json) -> CursorError {
    if let Some(structured) = structured_error(error) {
        return structured;
    }
    let code = error.get("code").and_then(Json::as_str).unwrap_or("unknown");
    let message = error.get("message").and_then(Json::as_str).unwrap_or("");
    let mut text = format!("Connect error {code}: {}", if message.is_empty() { "Unknown error" } else { message });
    if let Some(details) = summarize_details(error.get("details")) {
        text.push_str(&format!(" [details: {details}]"));
    }
    // Without a binary detail, Cursor's retry verdict survives only in the
    // detail's debug JSON.
    let status = if retryable_detail(error.get("details")) { Some(503) } else { connect_code_status(code) };
    CursorError { status, code: None, aborted: false, message: text }
}

/// The HTTP status of a Connect error code (the Connect protocol's own
/// mapping).
fn connect_code_status(code: &str) -> Option<u16> {
    Some(match code {
        "canceled" => 499,
        "invalid_argument" | "failed_precondition" | "out_of_range" => 400,
        "deadline_exceeded" => 504,
        "not_found" => 404,
        "already_exists" | "aborted" => 409,
        "permission_denied" => 403,
        "resource_exhausted" => 429,
        "unimplemented" => 501,
        "internal" | "unknown" | "data_loss" => 500,
        "unavailable" => 503,
        "unauthenticated" => 401,
        _ => return None,
    })
}

fn structured_error(error: &Json) -> Option<CursorError> {
    for entry in error.get("details")?.as_array()? {
        let kind = entry.get("type").and_then(Json::as_str).unwrap_or("");
        if kind != "aiserver.v1.ErrorDetails" && kind != "type.googleapis.com/aiserver.v1.ErrorDetails" {
            continue;
        }
        let Some(encoded) = entry.get("value").and_then(Json::as_str).filter(|value| !value.is_empty()) else {
            continue;
        };
        let Ok(bytes) = STANDARD.decode(encoded).or_else(|_| STANDARD_NO_PAD.decode(encoded.trim_end_matches('=')))
        else {
            continue;
        };
        let Ok(detail) = Msg::decode(&bytes) else { continue };
        let code = detail.uint(1);
        let name = error_name(code);
        let custom = detail.msg(2).unwrap_or_default();
        let title = custom.string(1);
        let body = custom.string(2);
        let retryable = custom.has(4).then(|| custom.bool(4));
        let joined: Vec<&str> = [title.trim(), body.trim()].into_iter().filter(|part| !part.is_empty()).collect();
        let fallback = name.map_or_else(|| format!("ERROR_{code}"), str::to_owned);
        let message = if joined.is_empty() { fallback.clone() } else { joined.join(": ") };
        let label = name.map_or(fallback, str::to_owned);
        let status = error_status(code).or_else(|| {
            let retry = retryable.unwrap_or_else(|| RETRYABLE_CODES.contains(&code));
            Some(if retry { 503 } else { 400 })
        });
        return Some(CursorError {
            status: if code == 21 { None } else { status },
            code: name,
            aborted: code == 21,
            message: format!("Cursor {label}: {message}"),
        });
    }
    None
}

fn retryable_detail(details: Option<&Json>) -> bool {
    details.and_then(Json::as_array).is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry.get("type").and_then(Json::as_str) == Some("aiserver.v1.ErrorDetails")
                && entry.pointer("/debug/details/isRetryable") == Some(&Json::Bool(true))
        })
    })
}

/// `type: debug` per detail, capped.
fn summarize_details(details: Option<&Json>) -> Option<String> {
    let parts: Vec<String> = details?
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let kind = entry.get("type").and_then(Json::as_str).filter(|kind| !kind.is_empty());
            let diagnostic = entry.get("debug").or_else(|| entry.get("value")).map(|value| match value {
                Json::String(text) => text.clone(),
                other => other.to_string(),
            });
            match (kind, diagnostic) {
                (Some(kind), Some(diagnostic)) => Some(format!("{kind}: {diagnostic}")),
                (Some(kind), None) => Some(kind.to_owned()),
                (None, Some(diagnostic)) => Some(diagnostic),
                (None, None) => None,
            }
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("; ");
    Some(if joined.chars().count() > 400 { format!("{}…", joined.chars().take(400).collect::<String>()) } else { joined })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{http::classify_error, providers::cursor::proto::Enc, types::ErrorClass};

    #[test]
    fn frames_split_across_chunks_decode_once_complete() {
        let mut bytes = frame(b"hello", 0);
        bytes.extend(frame(br#"{"error":{"code":"unavailable"}}"#, END_STREAM_FLAG));
        let mut decoder = FrameDecoder::default();
        decoder.push(&bytes[..3]);
        assert!(decoder.next_frame().is_none());
        decoder.push(&bytes[3..9]);
        assert!(decoder.next_frame().is_none(), "one payload byte still missing");
        decoder.push(&bytes[9..12]);
        assert_eq!(decoder.next_frame().unwrap().payload, b"hello");
        assert!(decoder.next_frame().is_none());
        decoder.push(&bytes[12..]);
        let end = decoder.next_frame().unwrap();
        assert_eq!(end.flags, END_STREAM_FLAG);
        assert_eq!(decoder.pending(), 0);
        assert_eq!(single_message(&frame(b"x", 0)), Some(&b"x"[..]));
        assert_eq!(single_message(&frame(b"x", END_STREAM_FLAG)), None);
    }

    #[test]
    fn a_clean_trailer_is_no_error() {
        assert_eq!(end_stream_error(b"{}"), None);
        assert!(end_stream_error(b"not json").is_some());
    }

    #[test]
    fn connect_codes_classify_like_http() {
        let exhausted = end_stream_error(br#"{"error":{"code":"resource_exhausted"}}"#).unwrap();
        assert_eq!(exhausted.render(), "HTTP 429: Connect error resource_exhausted: Unknown error");
        assert_eq!(classify_error(None, &exhausted.render()), ErrorClass::Retryable);
        let auth = end_stream_error(br#"{"error":{"code":"unauthenticated","message":"bad token"}}"#).unwrap();
        assert_eq!(classify_error(None, &auth.render()), ErrorClass::Auth);
    }

    #[test]
    fn structured_error_details_win() {
        let mut detail = Enc::new();
        detail.uint(1, 5).message(2, |custom| {
            custom.string(1, "Model unavailable").string(2, "try another");
        });
        let value = STANDARD_NO_PAD.encode(detail.finish());
        let trailer = json!({"error": {"code": "not_found", "details": [{"type": "aiserver.v1.ErrorDetails", "value": value}]}});
        let error = end_stream_error(trailer.to_string().as_bytes()).unwrap();
        assert_eq!(error.code, Some("BAD_MODEL_NAME"));
        assert_eq!(error.render(), "HTTP 404: Cursor BAD_MODEL_NAME: Model unavailable: try another");

        let mut provider = Enc::new();
        provider.uint(1, 57);
        let value = STANDARD.encode(provider.finish());
        let trailer = json!({"error": {"details": [{"type": "aiserver.v1.ErrorDetails", "value": value}]}});
        let error = end_stream_error(trailer.to_string().as_bytes()).unwrap();
        assert_eq!(error.status, Some(503), "PROVIDER_ERROR retries by default");

        let mut aborted = Enc::new();
        aborted.uint(1, 21);
        let value = STANDARD.encode(aborted.finish());
        let trailer = json!({"error": {"details": [{"type": "aiserver.v1.ErrorDetails", "value": value}]}});
        assert!(end_stream_error(trailer.to_string().as_bytes()).unwrap().aborted);
    }

    #[test]
    fn retryable_debug_detail_marks_transient() {
        let trailer = json!({"error": {"code": "internal", "message": "error", "details": [{"type": "aiserver.v1.ErrorDetails", "debug": {"details": {"isRetryable": true}}}]}});
        let error = end_stream_error(trailer.to_string().as_bytes()).unwrap();
        assert_eq!(error.status, Some(503));
        assert!(error.message.contains("[details: aiserver.v1.ErrorDetails:"));
    }

    #[test]
    fn unary_bodies_unwrap_their_first_frame() {
        let framed = frame(b"payload", 0);
        assert_eq!(unary_body(&framed), b"payload");
        assert_eq!(unary_body(b"\x0a\x01x"), b"\x0a\x01x");
    }
}
