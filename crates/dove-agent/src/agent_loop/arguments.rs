//! Tool-call arguments that aren't valid JSON. Providers hand those over as
//! the raw text (a string, not an object). Before anything runs or is kept,
//! [`repair`] tries a few conservative fixes of the slips models make: a
//! `"` inside a string left unescaped (C++'s `'"'`), a raw line break or
//! tab in a string, a trailing comma, and brackets left open after complete
//! values. Unterminated strings (truncated payloads) are never auto-closed.
//! The loop takes a repair only when the result parses and fits the tool's
//! schema ([`fits`]). What can't be repaired is reported where it breaks
//! ([`invalid`]); a `write` of several files keeps every entry that parsed
//! ([`salvage_files`]).

use dove_llm::Json;
use serde_json::{Map, json};

use crate::tools::util::truncate_chars;

/// A repaired call: its arguments and what was fixed.
#[derive(Debug)]
pub(super) struct Repaired {
    pub value: Json,
    pub fixes: Vec<&'static str>,
}

/// `raw` as an object after the fixes it needs; `None` when it needs none
/// that make it parse.
pub(super) fn repair(raw: &str) -> Option<Repaired> {
    let trimmed = raw.trim();
    // Arguments sent as a JSON string of the object.
    if let Ok(value @ Json::Object(_)) = serde_json::from_str::<Json>(trimmed) {
        return Some(Repaired { value, fixes: vec!["decoded arguments sent as a string"] });
    }
    // Arguments wrapped in a markdown JSON code fence.
    if let Some(inner) = strip_json_fence(trimmed) {
        if let Ok(value @ Json::Object(_)) = serde_json::from_str::<Json>(inner) {
            return Some(Repaired { value, fixes: vec!["unwrapped markdown JSON fence"] });
        }
        if let Some((text, mut fixes)) = relax(inner)
            && let Ok(value @ Json::Object(_)) = serde_json::from_str::<Json>(&text)
        {
            fixes.insert(0, "unwrapped markdown JSON fence");
            return Some(Repaired { value, fixes });
        }
    }
    let (text, fixes) = relax(trimmed)?;
    if fixes.is_empty() {
        return None;
    }
    match serde_json::from_str::<Json>(&text) {
        Ok(value @ Json::Object(_)) => Some(Repaired { value, fixes }),
        _ => None,
    }
}

fn strip_json_fence(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix("```")?;
    let nl = rest.find('\n')?;
    let lang = rest[..nl].trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("json") {
        return None;
    }
    let body = rest[nl + 1..].trim_end();
    body.strip_suffix("```").map(str::trim)
}

/// A tool call recovered from provider markup leaked into assistant prose.
#[derive(Debug, PartialEq)]
pub(super) struct SalvagedCall {
    pub name: String,
    pub arguments: Json,
    pub fix: &'static str,
}

/// Byte ranges of markdown fenced code blocks (```` ``` ```` / `~~~`) and
/// inline backtick spans so prose examples of `<tool_call>` / `<invoke>`
/// markup are never mistaken for live tool calls.
fn quoted_code_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("```") || rest.starts_with("~~~") {
            let fence = &rest[..3];
            let end = rest[3..].find(fence).map_or(text.len(), |at| i + 3 + at + 3);
            spans.push((i, end));
            i = end;
            continue;
        }
        if let Some(inner) = rest.strip_prefix('`')
            && let Some(stop) = inner.find(['`', '\n'])
            && inner[stop..].starts_with('`')
        {
            let end = i + 1 + stop + 1;
            spans.push((i, end));
            i = end;
            continue;
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
    spans
}

fn quoted_span_containing(pos: usize, spans: &[(usize, usize)]) -> Option<(usize, usize)> {
    spans.iter().copied().find(|&(start, end)| pos >= start && pos < end)
}

/// Unambiguously salvage leaked `<tool_call>` / `<invoke>` markup from prose
/// before falling back to a full rewind turn. Returns the remaining prose
/// (with the salvaged markup blocks removed) and the recovered calls.
/// Returns `None` if no supported markup is present or if any detected block
/// is ambiguous or names an unknown tool. Markup inside markdown fenced code
/// blocks or inline backticks is ignored.
pub(super) fn salvage_markup(text: &str, callable: &[String]) -> Option<(String, Vec<SalvagedCall>)> {
    let quoted = quoted_code_spans(text);
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut calls: Vec<SalvagedCall> = Vec::new();

    // 1. `<tool_call> ... </tool_call>` (JSON payload or `<function=NAME>` XML).
    if text.contains("<tool_call>") {
        let mut cursor = 0;
        while let Some(rel) = text[cursor..].find("<tool_call>") {
            let start = cursor + rel;
            if let Some((_, q_end)) = quoted_span_containing(start, &quoted) {
                cursor = q_end;
                continue;
            }
            let body_start = start + "<tool_call>".len();
            let close_rel = text[body_start..].find("</tool_call>")?;
            let body_end = body_start + close_rel;
            let end = body_end + "</tool_call>".len();
            let body = text[body_start..body_end].trim();
            let call = parse_tool_call_body(body)?;
            if !callable.iter().any(|known| known == &call.name) {
                return None;
            }
            spans.push((start, end));
            calls.push(call);
            cursor = end;
        }
    } else if text.contains("<invoke name=\"") || text.contains("<｜DSML｜invoke name=\"") {
        // 2. `<invoke name="...">` or `<｜DSML｜invoke name="...">` blocks.
        let (outer_start, outer_end, inner) = extract_invoke_wrapper(text, &quoted)?;
        let mut parsed = parse_invokes(inner)?;
        if parsed.is_empty() || parsed.iter().any(|call| !callable.iter().any(|known| known == &call.name)) {
            return None;
        }
        spans.push((outer_start, outer_end));
        calls.append(&mut parsed);
    } else {
        return None;
    }

    if calls.is_empty() {
        return None;
    }
    let mut cleaned = String::with_capacity(text.len());
    let mut prev = 0;
    for (start, end) in spans {
        cleaned.push_str(&text[prev..start]);
        prev = end;
    }
    cleaned.push_str(&text[prev..]);
    Some((cleaned.trim().to_owned(), calls))
}

fn parse_tool_call_body(body: &str) -> Option<SalvagedCall> {
    if let Some(rest) = body.strip_prefix("<function=") {
        let inner_end = rest.rfind("</function>")?;
        let gt = rest[..inner_end].find('>')?;
        let name = rest[..gt].trim();
        if name.is_empty() || name.contains('<') {
            return None;
        }
        let inner_start = gt + 1;
        let params_raw = &rest[inner_start..inner_end];
        let args = parse_angle_parameters(params_raw)?;
        return Some(SalvagedCall { name: name.to_owned(), arguments: args, fix: "salvaged leaked <tool_call><function=...> markup" });
    }
    let value = match serde_json::from_str::<Json>(body) {
        Ok(value @ Json::Object(_)) => value,
        _ => repair(body)?.value,
    };
    let obj = value.as_object()?;
    let name = obj.get("name")?.as_str()?.trim();
    if name.is_empty() {
        return None;
    }
    let raw_args = obj.get("arguments").or_else(|| obj.get("parameters")).or_else(|| obj.get("input"))?;
    let arguments = match raw_args {
        Json::Object(_) => raw_args.clone(),
        Json::String(s) => match serde_json::from_str::<Json>(s) {
            Ok(v @ Json::Object(_)) => v,
            _ => repair(s)?.value,
        },
        _ => return None,
    };
    Some(SalvagedCall { name: name.to_owned(), arguments, fix: "salvaged leaked <tool_call> JSON markup" })
}

fn parse_angle_parameters(mut raw: &str) -> Option<Json> {
    let mut map = Map::new();
    while let Some(pos) = raw.find("<parameter=") {
        let after = &raw[pos + "<parameter=".len()..];
        let gt = after.find('>')?;
        let key = after[..gt].trim();
        if key.is_empty() {
            return None;
        }
        let val_start = &after[gt + 1..];
        let end = val_start.find("</parameter>")?;
        let val_raw = val_start[..end].trim_matches(['\r', '\n']);
        map.insert(key.to_owned(), parse_param_value(val_raw, None));
        raw = &val_start[end + "</parameter>".len()..];
    }
    if !raw.trim().is_empty() {
        return None;
    }
    Some(Json::Object(map))
}

fn find_unquoted(text: &str, needle: &str, quoted: &[(usize, usize)]) -> Option<usize> {
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find(needle) {
        let pos = cursor + rel;
        if let Some((_, q_end)) = quoted_span_containing(pos, quoted) {
            cursor = q_end;
            continue;
        }
        return Some(pos);
    }
    None
}

fn extract_invoke_wrapper<'a>(text: &'a str, quoted: &[(usize, usize)]) -> Option<(usize, usize, &'a str)> {
    for (open, close) in [("<｜DSML｜tool_calls>", "</｜DSML｜tool_calls>"), ("<function_calls>", "</function_calls>")] {
        if let Some(start) = find_unquoted(text, open, quoted)
            && let Some(rel) = text[start + open.len()..].find(close)
        {
            let body_start = start + open.len();
            let body_end = body_start + rel;
            return Some((start, body_end + close.len(), &text[body_start..body_end]));
        }
    }
    for (open, close) in [("<｜DSML｜invoke name=\"", "</｜DSML｜invoke>"), ("<invoke name=\"", "</invoke>")] {
        if let Some(open_pos) = find_unquoted(text, open, quoted) {
            let tail = &text[open_pos..];
            let close_rel = tail.rfind(close)?;
            let close_end = open_pos + close_rel + close.len();
            return Some((open_pos, close_end, &text[open_pos..close_end]));
        }
    }
    None
}

fn parse_invokes(mut raw: &str) -> Option<Vec<SalvagedCall>> {
    let mut out = Vec::new();
    loop {
        raw = raw.trim_start();
        if raw.is_empty() {
            break;
        }
        let (dsml, rest) = if let Some(r) = raw.strip_prefix("<｜DSML｜invoke name=\"") {
            (true, r)
        } else {
            (false, raw.strip_prefix("<invoke name=\"")?)
        };
        let name_end = rest.find('"')?;
        let name = rest[..name_end].trim();
        let after_name = &rest[name_end + 1..];
        let gt = after_name.find('>')?;
        let body = &after_name[gt + 1..];
        let close_tag = if dsml { "</｜DSML｜invoke>" } else { "</invoke>" };
        let body_end = body.find(close_tag)?;
        let params_raw = &body[..body_end];
        let args = parse_named_parameters(params_raw, dsml)?;
        out.push(SalvagedCall {
            name: name.to_owned(),
            arguments: args,
            fix: if dsml { "salvaged leaked DSML <invoke> markup" } else { "salvaged leaked <invoke> markup" },
        });
        raw = &body[body_end + close_tag.len()..];
    }
    Some(out)
}

fn parse_named_parameters(mut raw: &str, dsml: bool) -> Option<Json> {
    let open_prefix = if dsml { "<｜DSML｜parameter " } else { "<parameter " };
    let close_tag = if dsml { "</｜DSML｜parameter>" } else { "</parameter>" };
    let mut map = Map::new();
    loop {
        raw = raw.trim_start();
        if raw.is_empty() {
            break;
        }
        let rest = raw.strip_prefix(open_prefix)?;
        let gt = rest.find('>')?;
        let attrs = &rest[..gt];
        let name_at = attrs.find("name=\"")?;
        let name_rest = &attrs[name_at + "name=\"".len()..];
        let key = &name_rest[..name_rest.find('"')?];
        let force_string = if attrs.contains("string=\"true\"") {
            Some(true)
        } else if attrs.contains("string=\"false\"") {
            Some(false)
        } else {
            None
        };
        let val_start = &rest[gt + 1..];
        let end = val_start.find(close_tag)?;
        let val_raw = &val_start[..end];
        map.insert(key.to_owned(), parse_param_value(val_raw, force_string));
        raw = &val_start[end + close_tag.len()..];
    }
    Some(Json::Object(map))
}

fn parse_param_value(raw: &str, force_string: Option<bool>) -> Json {
    if force_string == Some(true) {
        return Json::String(raw.to_owned());
    }
    let trimmed = raw.trim();
    let try_json = force_string == Some(false)
        || matches!(trimmed, "true" | "false" | "null")
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.parse::<i64>().is_ok();
    if try_json && let Ok(parsed) = serde_json::from_str::<Json>(trimmed) {
        return parsed;
    }
    Json::String(raw.to_owned())
}

/// Whether `value` fits `schema`: its type, required keys, declared
/// properties (and none else when `additionalProperties` is false) and
/// array items, as far as the schema says.
pub(super) fn fits(schema: &Json, value: &Json) -> bool {
    let typed = match &schema["type"] {
        Json::String(kind) => type_is(kind, value),
        Json::Array(kinds) => kinds.iter().filter_map(Json::as_str).any(|kind| type_is(kind, value)),
        _ => true,
    };
    if !typed {
        return false;
    }
    if let Some(object) = value.as_object() {
        let required = schema["required"].as_array().into_iter().flatten().filter_map(Json::as_str);
        if required.into_iter().any(|key| !object.contains_key(key)) {
            return false;
        }
        let properties = schema["properties"].as_object();
        for (key, field) in object {
            match properties.and_then(|properties| properties.get(key)) {
                Some(property) if !fits(property, field) => return false,
                None if schema["additionalProperties"] == false => return false,
                _ => {}
            }
        }
    }
    if let (Some(items), Some(array)) = (schema.get("items"), value.as_array()) {
        return array.iter().all(|item| fits(items, item));
    }
    true
}

fn type_is(kind: &str, value: &Json) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// The error for arguments that are still text: where they stop being
/// JSON, with the text around that point.
pub(super) fn invalid(name: &str, args: &Json) -> String {
    let Json::String(raw) = args else {
        return format!("Invalid arguments for `{name}`: expected a JSON object.");
    };
    match serde_json::from_str::<Json>(raw) {
        Err(error) if error.is_eof() => format!(
            "Invalid arguments for `{name}`: truncated JSON ({}) {}. Nothing ran; send the call again in full \
             (or split a large write into smaller steps).",
            error_kind(&error),
            place(raw, offset(raw, &error))
        ),
        Err(error) => format!(
            "Invalid arguments for `{name}`: not valid JSON ({}) {}. Nothing ran; send the call again with every `\"` \
             and line break inside a string escaped (`\\\"`, `\\n`).",
            error_kind(&error),
            place(raw, offset(raw, &error))
        ),
        Ok(_) => format!("Invalid arguments for `{name}`: expected a JSON object."),
    }
}

/// A multi-file `write` whose JSON breaks: every `files` entry that parses
/// (as is or repaired) and has a `path` and `content`, and the note that
/// says which didn't and where; `None` when no entry survives.
pub(super) fn salvage_files(raw: &str) -> Option<(Json, Option<String>)> {
    let start = files_start(raw)?;
    let mut kept = Vec::new();
    let mut broken = Vec::new();
    let mut at = start;
    let mut index = 0;
    loop {
        at = skip(raw, at, |c| c.is_whitespace() || c == ',');
        if at >= raw.len() || raw[at..].starts_with(']') {
            break;
        }
        let mut stream = serde_json::Deserializer::from_str(&raw[at..]).into_iter::<Json>();
        match stream.next() {
            Some(Ok(entry)) if is_file(&entry) => {
                kept.push(entry);
                at += stream.byte_offset();
            }
            Some(Ok(_)) => {
                broken.push(format!("files[{index}] is not an object with `path` and `content` ({})", place(raw, at)));
                at += stream.byte_offset();
            }
            Some(Err(error)) => {
                let fault = at + offset(&raw[at..], &error);
                // The next entry starts at the next `{"path"` past the break.
                let next = next_entry(raw, fault.max(at + 1));
                let end = next.unwrap_or(raw.len());
                // The entry on its own (its closers dropped), repaired.
                let piece = raw[at..end].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}'));
                let fixed = repair(piece);
                match fixed.filter(|fixed| is_file(&fixed.value)) {
                    Some(fixed) => kept.push(fixed.value),
                    None => {
                        let path = entry_path(&raw[at..]).map_or_else(String::new, |path| format!(" (`{path}`)"));
                        broken.push(format!("files[{index}]{path} breaks ({}) {}", error_kind(&error), place(raw, fault)));
                    }
                }
                match next {
                    Some(next) => at = next,
                    None => break,
                }
            }
            None => break,
        }
        index += 1;
    }
    if kept.is_empty() {
        return None;
    }
    let mut args = Map::new();
    let names: Vec<&str> = kept.iter().filter_map(|entry| entry["path"].as_str()).collect();
    if broken.is_empty() {
        args.insert("files".into(), Json::Array(kept));
        return Some((Json::Object(args), None));
    }
    let note = format!(
        "The call's JSON was broken: {}. Wrote the {} entr{} that parsed ({}); send the broken one{} again in a new \
         `write`, with every `\"` and line break inside a string escaped (`\\\"`, `\\n`).",
        broken.join("; "),
        kept.len(),
        if kept.len() == 1 { "y" } else { "ies" },
        names.join(", "),
        if broken.len() == 1 { "" } else { "s" },
    );
    args.insert("files".into(), Json::Array(kept));
    Some((Json::Object(args), Some(note)))
}

fn is_file(entry: &Json) -> bool {
    entry["path"].as_str().is_some_and(|path| !path.trim().is_empty()) && entry["content"].is_string()
}

/// Just past the `[` of a top-level `"files": [`.
fn files_start(raw: &str) -> Option<usize> {
    let key = raw.find("\"files\"")?;
    let colon = skip(raw, key + "\"files\"".len(), char::is_whitespace);
    raw[colon..].starts_with(':').then_some(())?;
    let open = skip(raw, colon + 1, char::is_whitespace);
    raw[open..].starts_with('[').then_some(open + 1)
}

/// The start of the next `{"path"` entry at or after `from`.
fn next_entry(raw: &str, from: usize) -> Option<usize> {
    let mut search = from;
    while let Some(found) = raw.get(search..)?.find('{') {
        let open = search + found;
        let key = skip(raw, open + 1, char::is_whitespace);
        if raw[key..].starts_with("\"path\"") {
            return Some(open);
        }
        search = open + 1;
    }
    None
}

/// A broken entry's `path`, when it shows before the break.
fn entry_path(entry: &str) -> Option<String> {
    let key = entry.find("\"path\"")?;
    let colon = skip(entry, key + "\"path\"".len(), char::is_whitespace);
    entry[colon..].starts_with(':').then_some(())?;
    let open = skip(entry, colon + 1, char::is_whitespace);
    let rest = entry[open..].strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(truncate_chars(&rest[..end], 120).0.into_owned())
}

/// The first byte at or after `from` that `pass` doesn't skip.
fn skip(text: &str, from: usize, pass: impl Fn(char) -> bool) -> usize {
    text.get(from..).map_or(text.len(), |rest| rest.find(|c: char| !pass(c)).map_or(text.len(), |at| from + at))
}

fn error_kind(error: &serde_json::Error) -> String {
    // "expected `,` or `}` at line 1 column 7490": the part before the place.
    let text = error.to_string();
    text.split(" at line ").next().unwrap_or(&text).to_owned()
}

/// The byte offset in `text` of `error` (its line and column).
fn offset(text: &str, error: &serde_json::Error) -> usize {
    let line_start: usize = text.split_inclusive('\n').take(error.line().saturating_sub(1)).map(str::len).sum();
    let mut at = (line_start + error.column().saturating_sub(1)).min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// `at character 7,490: …"before" ⟨here⟩ "after"…`.
fn place(text: &str, at: usize) -> String {
    const AROUND: usize = 40;
    let before: String = {
        let chars: Vec<char> = text[..at].chars().rev().take(AROUND).collect();
        chars.into_iter().rev().collect()
    };
    let after: String = text[at..].chars().take(AROUND / 2).collect();
    let position = text[..at].chars().count() + 1;
    format!("at character {position} of {}: …{before:?} ⟨here⟩ {after:?}…", text.chars().count())
}

/// `raw` with the fixes [`repair`] makes, and which it made. Returns `None`
/// when `raw` ends inside an unterminated string literal: auto-closing a cut
/// string would fabricate and execute a truncated command or file payload.
fn relax(raw: &str) -> Option<(String, Vec<&'static str>)> {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len() + 16);
    let mut fixes: Vec<&'static str> = Vec::new();
    fn fix(fixes: &mut Vec<&'static str>, what: &'static str) {
        if !fixes.contains(&what) {
            fixes.push(what);
        }
    }
    // Open `{`/`[`, the last significant byte out (and where), and the string.
    let mut stack: Vec<u8> = Vec::new();
    let mut last: Option<(u8, usize)> = None;
    let mut string: Option<bool> = None; // Some(is_key) inside a string
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        match string {
            Some(key) => match byte {
                b'\\' => match bytes.get(i + 1) {
                    Some(&next) => {
                        out.extend([byte, next]);
                        i += 1;
                    }
                    // Cut off mid-escape inside a string: truncated payload.
                    None => return None,
                },
                b'"' if closes(bytes, i, key, stack.last().copied()) => {
                    out.push(byte);
                    last = Some((byte, out.len() - 1));
                    string = None;
                }
                b'"' => {
                    out.extend(b"\\\"");
                    fix(&mut fixes, "escaped a quote inside a string");
                }
                b'\n' => {
                    out.extend(b"\\n");
                    fix(&mut fixes, "escaped a line break inside a string");
                }
                b'\r' => {
                    out.extend(b"\\r");
                    fix(&mut fixes, "escaped a line break inside a string");
                }
                b'\t' => {
                    out.extend(b"\\t");
                    fix(&mut fixes, "escaped a tab inside a string");
                }
                control if control < 0x20 => {
                    out.extend(format!("\\u{control:04x}").bytes());
                    fix(&mut fixes, "escaped a control character inside a string");
                }
                _ => out.push(byte),
            },
            None => {
                match byte {
                    b'"' => {
                        let key = stack.last() == Some(&b'{') && matches!(last, Some((b'{' | b',', _)));
                        string = Some(key);
                    }
                    b'{' | b'[' => stack.push(byte),
                    b'}' | b']' => {
                        if let Some((b',', at)) = last {
                            out.remove(at);
                            fix(&mut fixes, "dropped a trailing comma");
                        }
                        stack.pop();
                    }
                    _ => {}
                }
                out.push(byte);
                if !byte.is_ascii_whitespace() {
                    last = Some((byte, out.len() - 1));
                }
            }
        }
        i += 1;
    }
    if string.is_some() {
        return None;
    }
    if !stack.is_empty() {
        if let Some((b',', at)) = last {
            out.remove(at);
        }
        for open in stack.iter().rev() {
            out.push(if *open == b'{' { b'}' } else { b']' });
        }
        fix(&mut fixes, "closed the brackets left open");
    }
    Some((String::from_utf8(out).ok()?, fixes))
}

/// Whether the `"` at `at` inside a string ends it: what follows must be
/// what follows a string there (`:` after a key; after a value `,` and
/// the next key or item, or the container's end, or the end of the text).
fn closes(bytes: &[u8], at: usize, key: bool, container: Option<u8>) -> bool {
    let next = |from: usize| (from..bytes.len()).find(|&i| !bytes[i].is_ascii_whitespace());
    let Some(after) = next(at + 1) else { return true };
    match (key, bytes[after]) {
        (true, b':') => true,
        (true, _) => false,
        (false, b'}') => container == Some(b'{'),
        (false, b']') => container == Some(b'['),
        (false, b',') => match (container, next(after + 1)) {
            // A trailing comma, or the text ends after it.
            (_, None) => true,
            (Some(b'{'), Some(item)) => bytes[item] == b'}' || (bytes[item] == b'"' && key_follows(bytes, item)),
            (Some(b'['), Some(item)) => {
                matches!(bytes[item], b']' | b'"' | b'{' | b'[' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n')
            }
            _ => false,
        },
        _ => false,
    }
}

/// Whether the `"` at `at` opens a key: a short string on one line, then `:`.
fn key_follows(bytes: &[u8], at: usize) -> bool {
    let Some(len) = bytes[at + 1..].iter().take(200).position(|&byte| byte == b'"' || byte == b'\n') else { return false };
    let end = at + 1 + len;
    bytes[end] == b'"' && bytes[end + 1..].iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b':')
}

/// The fixes, for the session's record.
pub(super) fn record(id: &str, tool: &str, fixes: &[&str]) -> Json {
    json!({ "call": id, "tool": tool, "fixes": fixes })
}

/// Salvage record for leaked tool-call markup, including the model id.
pub(super) fn salvage_record(id: &str, tool: &str, model: &str, fixes: &[&str]) -> Json {
    json!({ "call": id, "tool": tool, "model": model, "fixes": fixes })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    /// A `files` entry as a model writes it, with `content` escaped right.
    fn entry(path: &str, content: &str) -> String {
        format!("{{\"path\": {}, \"content\": {}}}", json!(path), json!(content))
    }

    /// About 20k characters of C++ over six files.
    fn sources() -> Vec<(String, String)> {
        let body = "int f(int x) {\n    return x * 2; // doubles\n}\n".repeat(80);
        (0..6).map(|n| (format!("src/file{n}.cpp"), format!("#include \"file{n}.h\"\n{body}"))).collect()
    }

    fn write_call(entries: &[String]) -> String {
        format!("{{\"files\": [{}]}}", entries.join(", "))
    }

    /// The Discord run: a 22k multi-file `write` with one `'"'` left
    /// unescaped in C++ was refused whole, and all six files were written
    /// again on the next step.
    #[test]
    fn an_unescaped_quote_in_a_big_multi_file_write_is_repaired() {
        let files = sources();
        let mut entries: Vec<String> = files.iter().map(|(path, content)| entry(path, content)).collect();
        // json.cpp's `out.push_back('"');`, the quote not escaped.
        entries[3] = entries[3].replacen("return x * 2;", "out.push_back('\"'); return x * 2;", 1);
        let raw = write_call(&entries);
        assert!(raw.len() > 20_000 && serde_json::from_str::<Json>(&raw).is_err());
        let repaired = repair(&raw).expect("repaired");
        assert_eq!(repaired.fixes, ["escaped a quote inside a string"]);
        let written = repaired.value["files"].as_array().unwrap();
        assert_eq!(written.len(), 6);
        assert!(written[3]["content"].as_str().unwrap().contains("out.push_back('\"'); return x * 2;"));
        assert_eq!(written[0]["content"], json!(files[0].1));
        let write = crate::tools::Tool::spec(&crate::tools::write::WriteTool);
        assert!(fits(&write.parameters, &repaired.value));
    }

    #[test]
    fn line_breaks_trailing_commas_and_unclosed_brackets_are_repaired_but_cut_strings_are_refused() {
        let raw = "{\"path\": \"a.py\", \"content\": \"def f():\n\treturn 1\n\",}";
        let repaired = repair(raw).unwrap();
        assert_eq!(repaired.value, json!({ "path": "a.py", "content": "def f():\n\treturn 1\n" }));
        assert_eq!(repaired.fixes, ["escaped a line break inside a string", "escaped a tab inside a string", "dropped a trailing comma"]);
        // Unterminated strings mean a truncated payload — never auto-closed and run.
        assert!(repair("{\"command\": \"cargo test\", \"timeout\": 60, \"cwd\": \"crates/a").is_none());
        assert!(repair("{\"command\": \"cat << 'PY' > f.py\\nx = 1\\n").is_none());
        assert!(repair("{\"command\": \"echo hi\\").is_none());
        // Complete string values with only the outer brackets missing still repair.
        let unclosed_obj = repair("{\"command\": \"cargo test\", \"timeout\": 60").unwrap();
        assert_eq!(unclosed_obj.value, json!({ "command": "cargo test", "timeout": 60 }));
        assert_eq!(unclosed_obj.fixes, ["closed the brackets left open"]);
        let unclosed = repair("{\"files\": [{\"path\": \"a\", \"content\": \"x\"},").unwrap();
        assert_eq!(unclosed.value, json!({ "files": [{ "path": "a", "content": "x" }] }));
        let string = repair("{\"path\": \"a.txt\"}").unwrap();
        assert_eq!(string.fixes, ["decoded arguments sent as a string"]);
        // A quote that ends the value early in JSON-looking text isn't guessed at.
        assert!(repair("{\"content\": \"{\"a\": \"b\", \"c\": 1}\"}").is_none());
        assert!(repair("{\"command\": tru}").is_none(), "nothing a fix makes valid");
    }

    #[test]
    fn a_repair_must_fit_the_schema() {
        let schema = json!({
            "type": "object",
            "properties": { "op": { "type": "string" }, "steps": { "type": "array", "items": { "type": "object" } } },
            "required": ["op"],
            "additionalProperties": false,
        });
        assert!(fits(&schema, &json!({ "op": "open", "steps": [{}] })));
        assert!(!fits(&schema, &json!({ "steps": [] })), "required");
        assert!(!fits(&schema, &json!({ "op": 1 })), "type");
        assert!(!fits(&schema, &json!({ "op": "a", "steps": [1] })), "items");
        assert!(!fits(&schema, &json!({ "op": "a", "extra": true })), "no other properties");
    }

    /// What can't be repaired keeps every file that parsed and says which
    /// broke, where.
    #[test]
    fn a_broken_multi_file_write_keeps_the_files_that_parsed() {
        let files = sources();
        let mut entries: Vec<String> = files.iter().map(|(path, content)| entry(path, content)).collect();
        // Two quotes that read as the end of the string: no safe repair.
        entries[2] = entries[2].replacen("// doubles", "// says \"hi\", \"there\": ok", 1);
        let raw = write_call(&entries);
        assert!(repair(&raw).is_none());
        let (args, note) = salvage_files(&raw).expect("salvaged");
        let note = note.expect("says what broke");
        let kept: Vec<&str> = args["files"].as_array().unwrap().iter().map(|entry| entry["path"].as_str().unwrap()).collect();
        assert_eq!(kept, ["src/file0.cpp", "src/file1.cpp", "src/file3.cpp", "src/file4.cpp", "src/file5.cpp"]);
        assert!(
            note.starts_with("The call's JSON was broken: files[2] (`src/file2.cpp`) breaks (expected `,` or `}`) at character "),
            "{note}"
        );
        assert!(note.contains("⟨here⟩ \"hi\\\", \\\"there\\\": ok"), "{note}");
        assert!(note.contains("Wrote the 5 entries that parsed (src/file0.cpp, src/file1.cpp, src/file3.cpp"), "{note}");
        // Nothing parsed: no salvage. An entry its own repair fixes runs quietly.
        assert!(salvage_files("{\"files\": [{\"path\": \"a\", \"content\": tru}]}").is_none());
        let quiet = salvage_files(&write_call(&[entry("a", "x"), "{\"path\": \"b\", \"content\": \"say \"hi\"\"}".into()])).unwrap();
        assert_eq!(quiet, (json!({ "files": [{ "path": "a", "content": "x" }, { "path": "b", "content": "say \"hi\"" }] }), None));
        // A multi-file write cut off mid-string keeps the complete earlier file and refuses the truncated one.
        let cut_second = "{\"files\": [{\"path\": \"a.py\", \"content\": \"ok\\n\"}, {\"path\": \"b.py\", \"content\": \"half";
        assert!(repair(cut_second).is_none());
        let (args, note) = salvage_files(cut_second).expect("keeps complete entry");
        let kept: Vec<&str> = args["files"].as_array().unwrap().iter().map(|entry| entry["path"].as_str().unwrap()).collect();
        assert_eq!(kept, ["a.py"]);
        let note = note.expect("reports truncated entry");
        assert!(note.contains("files[1] (`b.py`)") && note.contains("Wrote the 1 entry that parsed (a.py)"), "{note}");
    }

    #[test]
    fn what_cannot_be_repaired_says_where_it_breaks() {
        let raw = Json::String("{\"command\": \"echo \"hi\" there\"}".into());
        let text = invalid("bash", &raw);
        assert!(text.starts_with("Invalid arguments for `bash`: not valid JSON (expected `,` or `}`) at character 20 of 30: …"), "{text}");
        assert!(text.contains("⟨here⟩ \"hi\\\" there\\\"}\"…"), "{text}");
        let cut = Json::String("{\"command\": \"cat << 'PY' > f.py\\nhalf".into());
        let cut_text = invalid("bash", &cut);
        assert!(cut_text.starts_with("Invalid arguments for `bash`: truncated JSON (EOF while parsing a string)"), "{cut_text}");
        assert!(cut_text.contains("Nothing ran; send the call again in full"), "{cut_text}");
        assert_eq!(invalid("bash", &json!(1)), "Invalid arguments for `bash`: expected a JSON object.");
    }

    #[test]
    fn markdown_fenced_json_arguments_are_repaired() {
        let raw = "```json\n{\"command\": \"cargo test\",}\n```";
        let repaired = repair(raw).expect("repaired fenced json");
        assert_eq!(repaired.value, json!({ "command": "cargo test" }));
        assert_eq!(repaired.fixes[0], "unwrapped markdown JSON fence");
    }

    #[test]
    fn unambiguous_leaked_tool_call_markup_is_salvaged_in_flight() {
        let callable: Vec<String> = ["read", "bash", "write"].into_iter().map(str::to_owned).collect();

        // 1. JSON `<tool_call>` with trailing comma repair.
        let text = "Let me check.\n<tool_call>\n{\"name\": \"read\", \"arguments\": {\"path\": \"src/main.rs\",}}\n</tool_call>";
        let (prose, calls) = salvage_markup(text, &callable).expect("salvaged json tool_call");
        assert_eq!(prose, "Let me check.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments, json!({ "path": "src/main.rs" }));

        // 2. `<tool_call><function=NAME>` XML style.
        let xml =
            "<tool_call><function=bash><parameter=command>cargo check</parameter><parameter=timeout>60</parameter></function></tool_call>";
        let (prose, calls) = salvage_markup(xml, &callable).expect("salvaged xml function");
        assert!(prose.is_empty());
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].arguments, json!({ "command": "cargo check", "timeout": 60 }));

        // 3. DeepSeek DSML `<invoke>` style.
        let dsml = "Running tests.\n<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"bash\">\n<｜DSML｜parameter name=\"command\" string=\"true\">cargo test</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>";
        let (prose, calls) = salvage_markup(dsml, &callable).expect("salvaged dsml");
        assert_eq!(prose, "Running tests.");
        assert_eq!(calls[0].name, "bash");
        assert_eq!(calls[0].arguments, json!({ "command": "cargo test" }));

        // 4. Unknown tool or unclosed markup is NOT salvaged (falls back safely to guard).
        assert!(salvage_markup("<tool_call>{\"name\":\"unknown\",\"arguments\":{}}</tool_call>", &callable).is_none());
        assert!(salvage_markup("<tool_call>{\"name\":\"read\"", &callable).is_none());

        // 5. Malformed / inverted tags never panic.
        assert!(salvage_markup("</invoke> prose <invoke name=\"read\">", &callable).is_none());
        assert!(salvage_markup("<tool_call><function=read</function>></tool_call>", &callable).is_none());

        // 6. Markup inside markdown fenced code blocks or inline backticks is ignored.
        let fenced = "Example:\n```xml\n<tool_call>{\"name\":\"read\",\"arguments\":{\"path\":\"a.rs\"}}</tool_call>\n```";
        assert!(salvage_markup(fenced, &callable).is_none());
        let tilde = "~~~\n<invoke name=\"read\"><parameter name=\"path\">a.rs</parameter></invoke>\n~~~";
        assert!(salvage_markup(tilde, &callable).is_none());
        let inline = "Format is `<tool_call>{\"name\":\"read\",\"arguments\":{\"path\":\"a.rs\"}}</tool_call>` here.";
        assert!(salvage_markup(inline, &callable).is_none());
    }
}
