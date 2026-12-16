//! Shared JSONC (JSON with comments and trailing commas) parsing and
//! tree-sitter-backed surgical byte-range editing.
//!
//! Comments (`//` and `/* ... */`), trailing commas, and UTF-8 BOMs are
//! masked to ASCII spaces of identical byte length (preserving `\n` and `\r`)
//! before parsing with `serde_json` and `tree-sitter-json`. Because the masked
//! buffer has the exact same byte length and line layout as the original text:
//!
//! - Parse errors report exact line and column numbers in the original file.
//! - Tree-sitter CST node spans map 1:1 to byte ranges in the original file,
//!   so UI edits replace only the targeted value or pair while keeping all
//!   user comments, key order, indentation, and trailing commas intact.

use std::fmt;

use serde_json::{Map, Value};
use tree_sitter::{Node, Parser};

/// A JSONC syntax error with 1-based line and column coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (line {}, column {})", self.message, self.line, self.column)
    }
}

impl std::error::Error for ParseError {}

/// Pass 1 of JSONC masking: replace UTF-8 BOM and `//` / `/* ... */` comments
/// with ASCII spaces while preserving `\n`, `\r`, strings, and byte offsets.
/// Also returns the `(start, end)` byte spans of every comment found.
fn mask_comments_with_spans(text: &str) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut bytes = text.as_bytes().to_vec();
    let len = bytes.len();
    let mut spans = Vec::new();

    // Mask UTF-8 BOM (EF BB BF) to 3 spaces so byte offsets remain unchanged.
    let mut i = 0;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes[0] = b' ';
        bytes[1] = b' ';
        bytes[2] = b' ';
        i = 3;
    }

    // Pass 1: mask comments to spaces, preserving `\n` and `\r`.
    let mut in_string = false;
    while i < len {
        let b = bytes[i];
        if in_string {
            if b == b'\\' && i + 1 < len {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match (b, bytes.get(i + 1).copied()) {
            (b'"', _) => {
                in_string = true;
                i += 1;
            }
            (b'/', Some(b'/')) => {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    if bytes[i] != b'\r' {
                        bytes[i] = b' ';
                    }
                    i += 1;
                }
                spans.push((start, i));
            }
            (b'/', Some(b'*')) => {
                let start = i;
                bytes[i] = b' ';
                bytes[i + 1] = b' ';
                i += 2;
                while i < len {
                    if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        bytes[i] = b' ';
                        bytes[i + 1] = b' ';
                        i += 2;
                        break;
                    }
                    if bytes[i] != b'\n' && bytes[i] != b'\r' {
                        bytes[i] = b' ';
                    }
                    i += 1;
                }
                spans.push((start, i));
            }
            _ => i += 1,
        }
    }

    (bytes, spans)
}

/// Pass 2 of JSONC masking: mask trailing commas (a comma whose next
/// non-whitespace byte is `}` or `]`) in a comment-masked buffer.
fn mask_trailing_commas(bytes: &mut [u8]) {
    let len = bytes.len();
    let mut j = 0;
    let mut in_string = false;
    while j < len {
        let b = bytes[j];
        if in_string {
            if b == b'\\' && j + 1 < len {
                j += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            j += 1;
            continue;
        }
        if b == b',' {
            let mut look = j + 1;
            while look < len && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look < len && matches!(bytes[look], b'}' | b']') {
                bytes[j] = b' ';
            }
        }
        j += 1;
    }
}

/// Replace comments (`//`, `/* */`), trailing commas, and a leading UTF-8 BOM
/// with ASCII spaces while keeping byte length and line/column offsets
/// identical to `text`.
///
/// Strings (and their escape sequences) are preserved untouched.
pub fn mask_jsonc(text: &str) -> String {
    let (mut bytes, _) = mask_comments_with_spans(text);
    mask_trailing_commas(&mut bytes);

    // Only ASCII delimiters and full comment/BOM spans were replaced with ASCII
    // spaces, so the buffer stays valid UTF-8 with identical byte length.
    debug_assert_eq!(bytes.len(), text.len());
    String::from_utf8(bytes).expect("masked JSONC preserves valid UTF-8")
}

/// Strip comments and trailing commas from JSONC, returning valid standard JSON.
/// Preserves line numbers and byte offsets (alias of [`mask_jsonc`]).
pub fn strip_jsonc(text: &str) -> String {
    mask_jsonc(text)
}

/// Parse any JSONC value with accurate line/column error reporting.
pub fn parse_value(text: &str) -> Result<Value, ParseError> {
    let masked = mask_jsonc(text);
    serde_json::from_str(&masked).map_err(|err| ParseError { message: err.to_string(), line: err.line(), column: err.column() })
}

/// Parse a JSONC document expected to be a JSON object (or empty/comments-only
/// -> `Ok(None)`).
pub fn parse_object(text: &str) -> Result<Option<Map<String, Value>>, ParseError> {
    let masked = mask_jsonc(text);
    if masked.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<Value>(&masked) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(_) => Err(ParseError { message: "expected a JSON object at top level".to_owned(), line: 1, column: 1 }),
        Err(err) => Err(ParseError { message: err.to_string(), line: err.line(), column: err.column() }),
    }
}

/// Parse `masked` with `tree-sitter-json`.
fn parse_tree(masked: &str) -> Option<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_json::LANGUAGE.into()).ok()?;
    parser.parse(masked, None)
}

/// Decode a JSON string literal node (`"..."`).
fn decode_string_node(node: Node<'_>, source: &str) -> Option<String> {
    let raw = source.get(node.start_byte()..node.end_byte())?;
    serde_json::from_str::<String>(raw).ok()
}

/// Find the 1-based `(line, column)` of a top-level key in a JSONC source,
/// used to annotate per-field validation diagnostics with source locations.
pub fn find_key_location(source: &str, key: &str) -> Option<(usize, usize)> {
    let masked = mask_jsonc(source);
    let tree = parse_tree(&masked)?;
    let root_obj = find_root_object(tree.root_node())?;
    let mut cursor = root_obj.walk();
    for child in root_obj.named_children(&mut cursor) {
        if child.kind() == "pair"
            && let Some(key_node) = child.child_by_field_name("key")
            && decode_string_node(key_node, &masked).as_deref() == Some(key)
        {
            let pos = key_node.start_position();
            return Some((pos.row + 1, pos.column + 1));
        }
    }
    None
}

fn find_root_object(root: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = root.walk();
    root.named_children(&mut cursor).find(|node| node.kind() == "object")
}

fn find_object_at_path<'a>(root_obj: Node<'a>, path: &[&str], masked: &str) -> Option<Node<'a>> {
    let mut current = root_obj;
    for segment in path {
        let mut cursor = current.walk();
        let mut next_obj = None;
        for child in current.named_children(&mut cursor) {
            if child.kind() == "pair"
                && let Some(key_node) = child.child_by_field_name("key")
                && decode_string_node(key_node, masked).as_deref() == Some(*segment)
                && let Some(val_node) = child.child_by_field_name("value")
                && val_node.kind() == "object"
            {
                next_obj = Some(val_node);
                break;
            }
        }
        current = next_obj?;
    }
    Some(current)
}

/// Detect the line ending style used in `source` (`"\r\n"` or `"\n"`).
fn detect_newline(source: &str) -> &'static str {
    if source.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Detect the indentation unit used in `source` (defaults to two spaces).
fn detect_indent(source: &str) -> String {
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }
        let indent_len = line.len() - trimmed.len();
        if indent_len > 0 {
            let indent = &line[..indent_len];
            if indent.starts_with('\t') {
                return "\t".to_owned();
            }
            if indent.chars().all(|c| c == ' ') {
                return indent.to_owned();
            }
        }
    }
    "  ".to_owned()
}

/// Leading whitespace on the line containing byte offset `pos`.
fn line_indent_at(source: &str, pos: usize) -> &str {
    let line_start = source[..pos].rfind('\n').map_or(0, |idx| idx + 1);
    let rest = &source[line_start..pos];
    let ws = rest.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
    &rest[..ws]
}

/// Format a JSON value cleanly using `indent_unit` and `base_indent` for
/// multi-line objects/arrays.
fn format_value(value: &Value, base_indent: &str, indent_unit: &str, nl: &str) -> String {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => serde_json::to_string(value).unwrap_or_default(),
        Value::Array(items) if items.is_empty() => "[]".to_owned(),
        Value::Object(map) if map.is_empty() => "{}".to_owned(),
        Value::Array(items) if items.iter().all(|v| !v.is_object() && !v.is_array()) && items.len() <= 4 => {
            let rendered = serde_json::to_string(value).unwrap_or_default();
            if rendered.len() <= 60 {
                return rendered;
            }
            format_multiline(value, base_indent, indent_unit, nl)
        }
        _ => format_multiline(value, base_indent, indent_unit, nl),
    }
}

fn format_multiline(value: &Value, base_indent: &str, indent_unit: &str, nl: &str) -> String {
    let pretty = serde_json::to_string_pretty(value).unwrap_or_default();
    let mut lines = pretty.lines();
    let Some(first) = lines.next() else {
        return pretty;
    };
    let mut out = String::from(first);
    for line in lines {
        out.push_str(nl);
        let leading_spaces = line.bytes().take_while(|b| *b == b' ').count();
        let depth = leading_spaces / 2;
        out.push_str(base_indent);
        for _ in 0..depth {
            out.push_str(indent_unit);
        }
        out.push_str(&line[leading_spaces..]);
    }
    out
}

/// Surgically set or remove a top-level key in a JSONC object, preserving all
/// comments, key ordering, trailing commas, and indentation verbatim.
///
/// Refuses to modify syntactically broken JSONC (returns `Err(ParseError)`).
pub fn set_top_level_key(source: &str, key: &str, value: Option<&Value>) -> Result<String, ParseError> {
    set_key_in_path(source, &[], key, value)
}

/// Surgically set or remove `key` inside an object at `parent_path` (empty for
/// top level). If an intermediate object in `parent_path` does not exist when
/// setting a value, it is created cleanly.
pub fn set_key_in_path(source: &str, parent_path: &[&str], key: &str, value: Option<&Value>) -> Result<String, ParseError> {
    // First validate the document syntactically so we never clobber a broken file.
    let parsed = parse_object(source)?;

    // Empty or comments-only file: initialize an object while preserving existing comments.
    if parsed.is_none() {
        let Some(val) = value else {
            return Ok(source.to_owned());
        };
        let nl = detect_newline(source);
        let indent = "  ";
        let nested_val = wrap_path(parent_path, key, val.clone());
        let mut out = source.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        out.push_str(&format_value(&nested_val, "", indent, nl));
        out.push_str(nl);
        return Ok(out);
    }

    // If a parent object along `parent_path` does not exist yet:
    if !parent_path.is_empty() {
        let masked = mask_jsonc(source);
        let tree =
            parse_tree(&masked).ok_or_else(|| ParseError { message: "failed to parse JSONC syntax tree".into(), line: 1, column: 1 })?;
        let root_obj = find_root_object(tree.root_node()).ok_or_else(|| ParseError {
            message: "expected a JSON object".into(),
            line: 1,
            column: 1,
        })?;
        if find_object_at_path(root_obj, parent_path, &masked).is_none() {
            let Some(val) = value else {
                return Ok(source.to_owned());
            };
            // Find deepest existing prefix and insert the rest as a new object.
            let mut prefix_len = parent_path.len();
            while prefix_len > 0 && find_object_at_path(root_obj, &parent_path[..prefix_len], &masked).is_none() {
                prefix_len -= 1;
            }
            let new_key = parent_path[prefix_len];
            let sub_value = wrap_path(&parent_path[prefix_len + 1..], key, val.clone());
            return set_key_in_path(source, &parent_path[..prefix_len], new_key, Some(&sub_value));
        }
    }

    let (comment_masked, comment_spans) = mask_comments_with_spans(source);
    let mut masked_bytes = comment_masked.clone();
    mask_trailing_commas(&mut masked_bytes);
    let masked = String::from_utf8(masked_bytes).expect("masked JSONC preserves valid UTF-8");
    let tree = parse_tree(&masked).ok_or_else(|| ParseError { message: "failed to parse JSONC syntax tree".into(), line: 1, column: 1 })?;
    let root_obj =
        find_root_object(tree.root_node()).ok_or_else(|| ParseError { message: "expected a JSON object".into(), line: 1, column: 1 })?;
    let target_obj = find_object_at_path(root_obj, parent_path, &masked).ok_or_else(|| ParseError {
        message: "target object path not found".into(),
        line: 1,
        column: 1,
    })?;

    let mut pairs: Vec<Node<'_>> = Vec::new();
    {
        let mut cursor = target_obj.walk();
        for child in target_obj.named_children(&mut cursor) {
            if child.kind() == "pair" {
                pairs.push(child);
            }
        }
    }

    let existing_idx =
        pairs.iter().position(|pair| pair.child_by_field_name("key").and_then(|k| decode_string_node(k, &masked)).as_deref() == Some(key));

    let nl = detect_newline(source);
    let indent_unit = detect_indent(source);

    match (existing_idx, value) {
        // Case 1: Update existing key's value in place (exact byte-range replacement).
        (Some(idx), Some(new_val)) => {
            let pair = pairs[idx];
            let val_node =
                pair.child_by_field_name("value").ok_or_else(|| ParseError { message: "malformed pair".into(), line: 1, column: 1 })?;
            let pair_indent = line_indent_at(source, pair.start_byte());
            let formatted = format_value(new_val, pair_indent, &indent_unit, nl);
            let mut out = String::with_capacity(source.len() + formatted.len());
            out.push_str(&source[..val_node.start_byte()]);
            out.push_str(&formatted);
            out.push_str(&source[val_node.end_byte()..]);
            Ok(out)
        }
        // Case 2: Remove existing key cleanly while preserving surrounding comments.
        (Some(idx), None) => Ok(remove_pair(source, &comment_masked, target_obj, &pairs, idx)),
        // Case 3: Key absent and removing -> no-op.
        (None, None) => Ok(source.to_owned()),
        // Case 4: Insert new key cleanly at the end of `target_obj`.
        (None, Some(new_val)) => {
            Ok(insert_pair(source, &comment_masked, &comment_spans, target_obj, &pairs, key, new_val, &indent_unit, nl))
        }
    }
}

fn wrap_path(path: &[&str], key: &str, value: Value) -> Value {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    let mut current = Value::Object(map);
    for segment in path.iter().rev() {
        let mut outer = Map::new();
        outer.insert((*segment).to_owned(), current);
        current = Value::Object(outer);
    }
    current
}

/// Remove `pairs[idx]` from `target_obj`, keeping valid JSONC commas and
/// preserving unrelated comments.
fn remove_pair(source: &str, comment_masked: &[u8], target_obj: Node<'_>, pairs: &[Node<'_>], idx: usize) -> String {
    let pair = pairs[idx];
    let pair_start = pair.start_byte();
    let pair_end = pair.end_byte();

    // Check if there is a real (non-comment) comma right after `pair`.
    let after_limit = if idx + 1 < pairs.len() { pairs[idx + 1].start_byte() } else { target_obj.end_byte().saturating_sub(1) };
    let trailing_comma = find_first_comma_in(comment_masked, pair_end, after_limit);

    let (del_start, del_end, prev_comma_to_drop) = if let Some(comma_pos) = trailing_comma {
        // Delete from pair start through its trailing comma.
        (pair_start, comma_pos + 1, None)
    } else if idx > 0 {
        // Last pair without trailing comma: also remove the comma after the previous pair!
        let prev_end = pairs[idx - 1].end_byte();
        let prev_comma = find_first_comma_in(comment_masked, prev_end, pair_start);
        (pair_start, pair_end, prev_comma)
    } else {
        // Only pair in the object.
        (pair_start, pair_end, None)
    };

    // Expand removal to full line(s) if the line contains only this pair (and whitespace).
    let line_start = source[..del_start].rfind('\n').map_or(0, |p| p + 1);
    let before_on_line = &source[line_start..del_start];
    let line_end_nl = source[del_end..].find('\n').map_or(source.len(), |off| del_end + off + 1);
    let after_on_line = source[del_end..line_end_nl].trim();

    let (final_start, final_end) =
        if before_on_line.trim().is_empty() && after_on_line.is_empty() { (line_start, line_end_nl) } else { (del_start, del_end) };

    if let Some(prev_comma) = prev_comma_to_drop
        && prev_comma < final_start
    {
        let mut out = String::with_capacity(source.len());
        out.push_str(&source[..prev_comma]);
        out.push_str(&source[prev_comma + 1..final_start]);
        out.push_str(&source[final_end..]);
        out
    } else {
        let mut out = String::with_capacity(source.len());
        out.push_str(&source[..final_start]);
        out.push_str(&source[final_end..]);
        out
    }
}

/// Insert a new `"key": value` pair at the end of `target_obj`, keeping
/// comments, indentation, and trailing comma style intact.
#[allow(clippy::too_many_arguments)] // Internal surgical-edit helper taking precomputed JSONC masks and spans.
fn insert_pair(
    source: &str,
    comment_masked: &[u8],
    comment_spans: &[(usize, usize)],
    target_obj: Node<'_>,
    pairs: &[Node<'_>],
    key: &str,
    value: &Value,
    indent_unit: &str,
    nl: &str,
) -> String {
    let close_brace = target_obj.end_byte().saturating_sub(1);
    let obj_indent = line_indent_at(source, target_obj.start_byte());
    let key_json = serde_json::to_string(key).expect("string serializes");

    if pairs.is_empty() {
        let entry_indent = format!("{obj_indent}{indent_unit}");
        let formatted_val = format_value(value, &entry_indent, indent_unit, nl);
        let obj_text = &source[target_obj.start_byte()..target_obj.end_byte()];
        if !obj_text.contains('\n') {
            // Single-line empty object `{}` -> expand cleanly to multi-line.
            let mut out = String::with_capacity(source.len() + formatted_val.len() + 32);
            out.push_str(&source[..target_obj.start_byte() + 1]);
            out.push_str(nl);
            out.push_str(&entry_indent);
            out.push_str(&key_json);
            out.push_str(": ");
            out.push_str(&formatted_val);
            out.push_str(nl);
            out.push_str(obj_indent);
            out.push_str(&source[close_brace..]);
            return out;
        }
        // Multi-line empty object (possibly containing comments before `}`).
        // Avoid landing inside a multi-line `/* ... */` block comment.
        let mut insert_at = source[..close_brace].rfind('\n').map_or(close_brace, |p| p + 1);
        if let Some(&(_, c_end)) = comment_spans.iter().find(|&&(s, e)| s < insert_at && insert_at < e) {
            insert_at = c_end.min(close_brace);
        }
        let mut out = String::with_capacity(source.len() + formatted_val.len() + 32);
        out.push_str(&source[..insert_at]);
        if !out.ends_with('\n') {
            out.push_str(nl);
        }
        out.push_str(&entry_indent);
        out.push_str(&key_json);
        out.push_str(": ");
        out.push_str(&formatted_val);
        out.push_str(nl);
        out.push_str(&source[insert_at..]);
        return out;
    }

    let last_pair = *pairs.last().expect("non-empty");
    let last_end = last_pair.end_byte();
    let entry_indent = line_indent_at(source, last_pair.start_byte());
    let formatted_val = format_value(value, entry_indent, indent_unit, nl);

    let trailing_comma = find_first_comma_in(comment_masked, last_end, close_brace);
    let has_trailing_comma = trailing_comma.is_some();
    let is_single_line = !source[target_obj.start_byte()..target_obj.end_byte()].contains('\n');

    if is_single_line {
        let mut out = String::with_capacity(source.len() + formatted_val.len() + 32);
        if let Some(comma_pos) = trailing_comma {
            // Insert after the existing trailing comma, preserving trailing-comma style.
            out.push_str(&source[..comma_pos + 1]);
            out.push(' ');
            out.push_str(&key_json);
            out.push_str(": ");
            out.push_str(&formatted_val);
            out.push(',');
            out.push_str(&source[comma_pos + 1..]);
        } else {
            out.push_str(&source[..last_end]);
            out.push(',');
            out.push(' ');
            out.push_str(&key_json);
            out.push_str(": ");
            out.push_str(&formatted_val);
            out.push_str(&source[last_end..]);
        }
        return out;
    }

    // Multi-line object: if the last pair lacks a trailing comma, place `,`
    // right at `last_end` (BEFORE any inline comment on that line!), then
    // insert the new pair after `last_pair`'s line (advancing past any
    // enclosing multi-line `/* ... */` block comment).
    let mut search_from = trailing_comma.map_or(last_end, |p| p + 1);
    let after_last_line = loop {
        let candidate = source[search_from..close_brace].find('\n').map_or(close_brace, |off| search_from + off + 1);
        if let Some(&(_, c_end)) = comment_spans.iter().find(|&&(s, e)| s < candidate && candidate < e) {
            search_from = c_end.min(close_brace);
            if search_from >= close_brace {
                break close_brace;
            }
            continue;
        }
        break candidate;
    };

    let mut out = String::with_capacity(source.len() + formatted_val.len() + 32);
    out.push_str(&source[..last_end]);
    if !has_trailing_comma {
        out.push(',');
    }
    out.push_str(&source[last_end..after_last_line]);
    if !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(entry_indent);
    out.push_str(&key_json);
    out.push_str(": ");
    out.push_str(&formatted_val);
    if has_trailing_comma {
        out.push(',');
    }
    out.push_str(nl);
    out.push_str(&source[after_last_line..]);
    out
}

/// Find the byte offset of the first `,` in `comment_masked[start..end]`
/// (Pass 1 buffer where comments are spaces and trailing commas remain `,`).
fn find_first_comma_in(comment_masked: &[u8], start: usize, end: usize) -> Option<usize> {
    let end = end.min(comment_masked.len());
    (start..end).find(|&idx| comment_masked[idx] == b',')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_comments_trailing_commas_and_bom() {
        let src = "\u{feff}// Top comment\n{\n  /* block\n     comment */\n  \"editor.tab_size\": 2, // inline\n  \"files.hide\": [\"dist\", \"target\",],\n}\n";
        let obj = parse_object(src).unwrap().unwrap();
        assert_eq!(obj["editor.tab_size"], json!(2));
        assert_eq!(obj["files.hide"], json!(["dist", "target"]));
    }

    #[test]
    fn preserves_comment_and_string_delimiters() {
        let src = r#"{ "url": "https://example.com/*not-a-comment*/", "arr": ["a,}",], }"#;
        let obj = parse_object(src).unwrap().unwrap();
        assert_eq!(obj["url"], json!("https://example.com/*not-a-comment*/"));
        assert_eq!(obj["arr"], json!(["a,}"]));
    }

    #[test]
    fn error_reports_exact_line_and_column_through_comments() {
        let src = "{\n  // line 2 comment\n  /* line 3\n     line 4 */\n  \"bad\": tru,\n}\n";
        let err = parse_object(src).unwrap_err();
        assert_eq!(err.line, 5);
    }

    #[test]
    fn surgical_update_preserves_comments_order_and_trailing_commas() {
        let src = "\
// My dotfiles settings
{
  // Keep 4 spaces for Rust
  \"appearance.theme\": \"dark\", // favorite theme
  \"editor.tab_size\": 4, // default width
  /* End comment */
}
";
        let edited = set_top_level_key(src, "editor.tab_size", Some(&json!(2))).unwrap();
        let expected = "\
// My dotfiles settings
{
  // Keep 4 spaces for Rust
  \"appearance.theme\": \"dark\", // favorite theme
  \"editor.tab_size\": 2, // default width
  /* End comment */
}
";
        assert_eq!(edited, expected);
    }

    #[test]
    fn surgical_insert_preserves_inline_comment_on_previous_line() {
        let src = "{\n  \"appearance.theme\": \"dark\" // inline comment\n}\n";
        let edited = set_top_level_key(src, "editor.tab_size", Some(&json!(2))).unwrap();
        assert!(edited.contains("\"appearance.theme\": \"dark\", // inline comment"), "got:\n{edited}");
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj["appearance.theme"], json!("dark"));
        assert_eq!(obj["editor.tab_size"], json!(2));
    }

    #[test]
    fn surgical_insert_respects_trailing_comma_and_4_space_indent() {
        let src = "{\n    // four spaces\n    \"appearance.theme\": \"light\",\n}\n";
        let edited = set_top_level_key(src, "editor.tab_size", Some(&json!(2))).unwrap();
        assert!(edited.contains("    \"editor.tab_size\": 2,"), "got:\n{edited}");
        assert!(edited.contains("    // four spaces"));
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj["editor.tab_size"], json!(2));
    }

    #[test]
    fn surgical_remove_preserves_other_keys_and_comments() {
        let src = "\
{
  // keep me
  \"appearance.theme\": \"light\",
  \"editor.tab_size\": 2
}
";
        let edited = set_top_level_key(src, "editor.tab_size", None).unwrap();
        assert!(edited.contains("// keep me"), "got:\n{edited}");
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj.len(), 1);
        assert_eq!(obj["appearance.theme"], json!("light"));
    }

    #[test]
    fn surgical_edit_refuses_broken_jsonc() {
        let broken = "{\n  \"editor.tab_size\": 2\n";
        assert!(set_top_level_key(broken, "editor.tab_size", Some(&json!(4))).is_err());
    }

    #[test]
    fn finds_key_location_in_jsonc() {
        let src = "{\n  // comment\n  \"editor.tab_size\": 999\n}\n";
        assert_eq!(find_key_location(src, "editor.tab_size"), Some((3, 3)));
    }

    #[test]
    fn nested_path_edit_creates_and_updates_language_block() {
        let src = "{\n  // base\n  \"editor.tab_size\": 2\n}\n";
        let edited = set_key_in_path(src, &["[rust]"], "editor.tab_size", Some(&json!(4))).unwrap();
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj["editor.tab_size"], json!(2));
        assert_eq!(obj["[rust]"]["editor.tab_size"], json!(4));
        let edited2 = set_key_in_path(&edited, &["[rust]"], "editor.tab_size", Some(&json!(8))).unwrap();
        let obj2 = parse_object(&edited2).unwrap().unwrap();
        assert_eq!(obj2["[rust]"]["editor.tab_size"], json!(8));
    }

    #[test]
    fn commas_inside_trailing_comments_are_not_treated_as_trailing_commas() {
        let src = "{\n  \"editor.tab_size\": 2 // e.g., 2 or 4\n}\n";
        let inserted = set_top_level_key(src, "appearance.theme", Some(&json!("dark"))).unwrap();
        let obj = parse_object(&inserted).unwrap().unwrap();
        assert_eq!(obj["editor.tab_size"], json!(2));
        assert_eq!(obj["appearance.theme"], json!("dark"));
        assert!(inserted.contains("// e.g., 2 or 4"), "comment preserved:\n{inserted}");

        let removed = set_top_level_key(src, "editor.tab_size", None).unwrap();
        let obj_after_remove = parse_object(&removed).unwrap().unwrap();
        assert!(obj_after_remove.is_empty());
        assert!(removed.contains("// e.g., 2 or 4"), "comment preserved:\n{removed}");
    }

    #[test]
    fn single_line_object_with_trailing_comma_inserts_valid_jsonc() {
        let src = r#"{"a": 1,}"#;
        let edited = set_top_level_key(src, "b", Some(&json!(2))).unwrap();
        assert_eq!(edited, r#"{"a": 1, "b": 2,}"#);
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj["a"], json!(1));
        assert_eq!(obj["b"], json!(2));
    }

    #[test]
    fn multiline_block_comments_are_not_split_on_insert() {
        let src = "{\n  \"a\": 1 /* note\n  continued */\n}\n";
        let edited = set_top_level_key(src, "b", Some(&json!(2))).unwrap();
        let obj = parse_object(&edited).unwrap().unwrap();
        assert_eq!(obj["a"], json!(1));
        assert_eq!(obj["b"], json!(2));
        assert!(edited.contains("/* note\n  continued */"), "block comment intact:\n{edited}");

        let empty_src = "{\n  /* note\n  continued */ }\n";
        let empty_edited = set_top_level_key(empty_src, "a", Some(&json!(1))).unwrap();
        let empty_obj = parse_object(&empty_edited).unwrap().unwrap();
        assert_eq!(empty_obj["a"], json!(1));
        assert!(empty_edited.contains("/* note\n  continued */"), "empty-obj block comment intact:\n{empty_edited}");
    }
}
