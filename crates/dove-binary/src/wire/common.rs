//! What every reply shares: its status, why it is partial, addresses, the
//! binary a request names, and in-band errors.

use serde_json::{Value, json};

use super::text;

/// `budget_ms` for calls that may build an index: long enough to answer a
/// cold binary in one call, short enough to report progress.
pub const PREPARE_BUDGET_MS: u64 = 15_000;

/// The answer state every reply carries in `status`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    Complete,
    Partial,
    NotFound,
    Unsupported,
    Failed,
    /// An index is being built; the same call later answers.
    Preparing,
    Busy,
    #[default]
    Missing,
    Other(String),
}

impl Status {
    pub fn parse(value: &Value) -> Status {
        match value.as_str() {
            Some("complete") => Status::Complete,
            Some("partial") => Status::Partial,
            Some("not_found") => Status::NotFound,
            Some("unsupported") => Status::Unsupported,
            Some("failed") => Status::Failed,
            Some("preparing") => Status::Preparing,
            Some("busy") => Status::Busy,
            Some(other) => Status::Other(text::label(other)),
            None => Status::Missing,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Status::Complete => "complete",
            Status::Partial => "partial",
            Status::NotFound => "not found",
            Status::Unsupported => "unsupported",
            Status::Failed => "failed",
            Status::Preparing => "preparing",
            Status::Busy => "busy",
            Status::Missing => "unknown",
            Status::Other(other) => other,
        }
    }

    /// The reply holds an answer, possibly incomplete.
    pub fn has_answer(&self) -> bool {
        matches!(self, Status::Complete | Status::Partial | Status::Missing)
    }

    /// Rows a tolerant reader skipped make a complete answer partial; other
    /// states stay as the engine said.
    pub fn with_skipped(self, skipped: usize) -> Self {
        if skipped > 0 && self == Status::Complete { Status::Partial } else { self }
    }
}

/// The rows `parse` reads, and how many it skipped.
pub fn parse_rows<T>(rows: &[Value], parse: impl FnMut(&Value) -> Option<T>) -> (Vec<T>, usize) {
    let parsed: Vec<T> = rows.iter().filter_map(parse).collect();
    let skipped = rows.len() - parsed.len();
    (parsed, skipped)
}

/// The note for rows a reader skipped.
pub fn malformed_rows(count: usize, kind: &str) -> String {
    let noun = if count == 1 { "row" } else { "rows" };
    format!("Could not read {count} malformed {kind} {noun}.")
}

/// Progress of a `preparing` reply, to repeat the same call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preparing {
    /// 0 to 1, when the engine says.
    pub progress: Option<f32>,
    pub stage: Option<String>,
}

impl Preparing {
    pub fn parse(reply: &Value) -> Preparing {
        let preparing = &reply["preparing"];
        let progress = ["progress", "fraction", "progress_fraction"]
            .iter()
            .find_map(|key| preparing[*key].as_f64().or_else(|| reply[*key].as_f64()))
            .map(|fraction| fraction as f32);
        let stage = ["stage", "index", "building", "phase"].iter().find_map(|key| preparing[*key].as_str()).map(text::label);
        Preparing { progress, stage }
    }
}

/// Why an answer is partial: one readable entry per incomplete source.
pub fn partial_reasons(reply: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match &reply["partial_reasons"] {
        Value::Object(map) => {
            for (source, reason) in map {
                out.push(format!("{source}: {}", describe_reason(reason)));
            }
        }
        Value::Array(items) => out.extend(items.iter().map(describe_reason)),
        Value::Null => {}
        other => out.push(describe_reason(other)),
    }
    if out.is_empty() {
        for key in ["index", "function_index", "reference_index"] {
            let completeness = &reply[key]["completeness"];
            if completeness.is_object() && completeness["state"] != "complete" {
                out.push(format!("{key}: {}", describe_reason(completeness)));
            }
        }
    }
    if out.is_empty()
        && let Some(sources) = reply["partial"].as_array()
    {
        out.extend(sources.iter().map(|source| format!("{}: incomplete", source.as_str().unwrap_or("?"))));
    }
    out.iter().map(|reason| text::label(reason)).collect()
}

/// One completeness record, short.
fn describe_reason(reason: &Value) -> String {
    match reason {
        Value::String(text) => text.clone(),
        Value::Object(map) => {
            let mut parts = Vec::new();
            if let Some(state) = map.get("state").and_then(Value::as_str) {
                parts.push(state.to_owned());
            }
            if let Some(bounded) = map.get("bounded_by") {
                parts.push(format!("bounded by {}", compact_list(bounded)));
            }
            if let Some(reasons) = map.get("reasons").and_then(Value::as_array) {
                let names: Vec<String> = reasons
                    .iter()
                    .map(|reason| match reason {
                        Value::Object(fields) => {
                            let kind = fields.get("kind").or_else(|| fields.get("reason")).and_then(Value::as_str).unwrap_or("reason");
                            let detail = fields.get("warning").and_then(Value::as_str);
                            match (fields.get("bytes").and_then(Value::as_u64), detail) {
                                (Some(bytes), _) => format!("{kind} ({bytes} bytes)"),
                                (None, Some(text)) if kind == "warning" => text.to_owned(),
                                (None, Some(text)) => format!("{kind}: {text}"),
                                (None, None) => kind.to_owned(),
                            }
                        }
                        other => compact_list(other),
                    })
                    .collect();
                if !names.is_empty() {
                    parts.push(names.join(", "));
                }
            }
            if parts.is_empty() { reason.to_string() } else { parts.join("; ") }
        }
        other => compact_list(other),
    }
}

fn compact_list(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            items.iter().map(|item| item.as_str().map_or_else(|| item.to_string(), str::to_owned)).collect::<Vec<_>>().join(", ")
        }
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A list of strings, as labels; anything else is empty.
pub fn string_list(value: &Value) -> Vec<String> {
    value.as_array().map(|items| items.iter().filter_map(|item| item.as_str().map(text::label)).collect()).unwrap_or_default()
}

/// A `0x…` address, or a number.
pub fn parse_address(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => {
            let text = text.trim();
            let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
            u64::from_str_radix(digits, 16).ok()
        }
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

/// An address as the engine writes it: `0x` and lowercase hexadecimal.
pub fn hex(address: u64) -> String {
    format!("0x{address:x}")
}

/// A count or offset of a page.
pub fn page_number(value: &Value) -> Option<usize> {
    usize::try_from(value.as_u64()?).ok()
}

/// A binary ID: the SHA-256 of the file, in lowercase hexadecimal.
pub fn valid_binary_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// An error a tool reports inside an otherwise normal reply (an `error`
/// key), which must not be taken for an empty page.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplyError {
    /// The page did not fit `max_reply_bytes`: repeat the call at the same
    /// offset with at least `required` bytes (at most `maximum`).
    BudgetTooSmall {
        offset: Option<u64>,
        required: Option<u64>,
        maximum: Option<u64>,
    },
    Other(String),
}

pub fn reply_error(reply: &Value) -> Option<ReplyError> {
    if reply["status"] == "reply_budget_too_small" || reply["error"] == "reply_budget_too_small" {
        return Some(ReplyError::BudgetTooSmall {
            offset: reply["retry_offset"].as_u64(),
            required: reply["required_bytes"].as_u64(),
            maximum: reply["maximum_reply_bytes"].as_u64(),
        });
    }
    let error = reply.get("error").filter(|error| !error.is_null())?;
    let code = error.as_str().map_or_else(|| error.to_string(), str::to_owned);
    Some(ReplyError::Other(text::label(&match reply["message"].as_str() {
        Some(message) => format!("{code}: {message}"),
        None => code,
    })))
}

/// The reply's `message`, or `fallback`, as a label.
pub fn reply_message(reply: &Value, fallback: &str) -> String {
    text::label(reply["message"].as_str().unwrap_or(fallback))
}

/// The note to show when the store's records are not authenticated (a
/// store this installation did not write).
pub fn store_note(reply: &Value) -> Option<String> {
    let provenance = &reply["store_provenance"];
    if provenance["authenticated"].as_bool() != Some(false) {
        return None;
    }
    provenance["records"].as_str().or_else(|| provenance["note"].as_str()).map(text::label)
}

/// How a request names a binary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BinaryRef {
    /// A path inside one of the server's import roots.
    Path(String),
    /// An imported binary's ID ([`valid_binary_id`]).
    Id(String),
}

impl BinaryRef {
    /// Add `path` or `binary_id` to a request's arguments.
    pub fn insert(&self, arguments: &mut Value) {
        match self {
            BinaryRef::Path(path) => arguments["path"] = json!(path),
            BinaryRef::Id(id) => arguments["binary_id"] = json!(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_and_answers() {
        assert_eq!(Status::parse(&json!("partial")), Status::Partial);
        assert_eq!(Status::parse(&json!(null)), Status::Missing);
        assert_eq!(Status::parse(&json!("odd\u{202e}")).label(), r"odd\u{202e}");
        assert!(Status::Partial.has_answer() && !Status::Preparing.has_answer());
        assert_eq!(Status::Complete.with_skipped(1), Status::Partial);
        assert_eq!(Status::NotFound.with_skipped(1), Status::NotFound);
    }

    #[test]
    fn partial_reasons_read_every_shape_the_engine_writes() {
        // find_string: per source, with nested reasons.
        let reply = json!({"partial_reasons": {"function_index": {"state": "incomplete", "reasons": [
            {"reason": "warning", "warning": "control flow has unresolved successors"},
            {"reason": "unexplored", "bytes": 5201}
        ]}}});
        assert_eq!(
            partial_reasons(&reply),
            ["function_index: incomplete; control flow has unresolved successors, unexplored (5201 bytes)"]
        );
        // list_functions: the index's completeness.
        let reply = json!({"index": {"completeness": {"state": "incomplete", "reasons": [{"reason": "function_index_partial"}]}}});
        assert_eq!(partial_reasons(&reply), ["index: incomplete; function_index_partial"]);
        assert_eq!(partial_reasons(&json!({"partial": ["reference_index"]})), ["reference_index: incomplete"]);
        assert!(partial_reasons(&json!({"status": "complete"})).is_empty());
    }

    #[test]
    fn addresses_and_ids() {
        assert_eq!(parse_address(&json!("0x140001000")), Some(0x1_4000_1000));
        assert_eq!(parse_address(&json!("0XFF")), Some(255));
        assert_eq!(parse_address(&json!(16)), Some(16));
        assert_eq!(parse_address(&json!("140001000")), None);
        assert_eq!(hex(0x1_4000_1000), "0x140001000");
        assert!(valid_binary_id(&"a".repeat(64)));
        assert!(!valid_binary_id(&"A".repeat(64)) && !valid_binary_id("abc"));
    }

    #[test]
    fn in_band_errors_are_not_empty_pages() {
        let budget =
            json!({"status": "reply_budget_too_small", "retry_offset": 40, "required_bytes": 70000, "maximum_reply_bytes": 1572864});
        assert_eq!(
            reply_error(&budget),
            Some(ReplyError::BudgetTooSmall { offset: Some(40), required: Some(70000), maximum: Some(1_572_864) })
        );
        assert_eq!(
            reply_error(&json!({"error": "worker_exited", "message": "stack_overflow"})),
            Some(ReplyError::Other("worker_exited: stack_overflow".to_owned()))
        );
        assert_eq!(reply_error(&json!({"error": null, "status": "complete"})), None);
    }

    #[test]
    fn a_binary_is_named_by_path_or_id() {
        let mut arguments = json!({"limit": 10});
        BinaryRef::Path("bin/app.exe".to_owned()).insert(&mut arguments);
        assert_eq!(arguments, json!({"limit": 10, "path": "bin/app.exe"}));
        let mut arguments = json!({});
        BinaryRef::Id("f".repeat(64)).insert(&mut arguments);
        assert_eq!(arguments["binary_id"], "f".repeat(64));
    }
}
