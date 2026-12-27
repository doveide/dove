//! Helpers the builtin tools share: argument access and plain results,
//! path handling, text-file conventions and truncation.

mod paths;
mod recycle;
mod text;

#[cfg(test)]
mod tests;

use dove_llm::{Content, Json};

pub use paths::{
    canonical_key, display_path, home_dir, is_safe_segment, is_safe_session_id, lexical_normalize, resolve_path, resolve_path_in,
    safe_session_dir_name, sanitize_agent_name, slash, validate_agent_name,
};
pub use recycle::recycle;
pub use text::{
    TextFile, format_bytes, io_message, json_quote, normalize_to_lf, read_bytes, read_text_file, rename_over, replace_file, split_lines,
    temp_beside, truncate_bytes, truncate_chars, write_file,
};

use super::{ToolDetails, ToolOutput};

/// A bare text block.
pub fn text(text: impl Into<String>) -> Content {
    Content::Text { text: text.into(), text_signature: None }
}

/// A successful plain-text result.
pub fn ok(body: impl Into<String>) -> ToolOutput {
    ToolOutput { content: vec![text(body)], is_error: false, details: ToolDetails::default() }
}

/// A failed plain-text result.
pub fn err(body: impl Into<String>) -> ToolOutput {
    ToolOutput { content: vec![text(body)], is_error: true, details: ToolDetails::default() }
}

/// A string argument; `None` when absent, null or not a string.
pub fn str_arg<'a>(args: &'a Json, key: &str) -> Option<&'a str> {
    args.get(key)?.as_str()
}

/// A boolean argument; also accepts the strings `"true"`/`"false"`, which
/// weaker models send.
pub fn bool_arg(args: &Json, key: &str) -> Option<bool> {
    match args.get(key)? {
        Json::Bool(value) => Some(*value),
        Json::String(value) if value.eq_ignore_ascii_case("true") => Some(true),
        Json::String(value) if value.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// A number argument; also accepts a numeric string.
pub fn num_arg(args: &Json, key: &str) -> Option<f64> {
    match args.get(key)? {
        Json::Number(value) => value.as_f64(),
        Json::String(value) => value.trim().parse().ok().filter(|n: &f64| n.is_finite()),
        _ => None,
    }
}
