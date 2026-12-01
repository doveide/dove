//! Tool-call arguments that aren't valid JSON. Providers hand those over as
//! the raw text (a string, not an object). Before anything runs or is kept,
//! [`repair`] tries a few conservative fixes of the slips models make: a
//! `"` inside a string left unescaped (C++'s `'"'`), a raw line break or
//! tab in a string, a trailing comma, and a call that ends with its last
//! string or brackets left open. The loop takes a repair only when the
//! result parses and fits the tool's schema ([`fits`]). What can't be
//! repaired is reported where it breaks ([`invalid`]); a `write` of several
//! files keeps every entry that parsed ([`salvage_files`]).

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
    // Arguments sent as a JSON string of the object.
    if let Ok(value @ Json::Object(_)) = serde_json::from_str::<Json>(raw.trim()) {
        return Some(Repaired { value, fixes: vec!["decoded arguments sent as a string"] });
    }
    let (text, fixes) = relax(raw.trim());
    if fixes.is_empty() {
        return None;
    }
    match serde_json::from_str::<Json>(&text) {
        Ok(value @ Json::Object(_)) => Some(Repaired { value, fixes }),
        _ => None,
    }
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
                _ => {},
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
            },
            Some(Ok(_)) => {
                broken.push(format!("files[{index}] is not an object with `path` and `content` ({})", place(raw, at)));
                at += stream.byte_offset();
            },
            Some(Err(error)) => {
                let fault = at + offset(&raw[at..], &error);
                // The next entry starts at the next `{"path"` past the break.
                let next = next_entry(raw, fault.max(at + 1));
                let end = next.map_or(raw.len(), |next| next);
                // The entry on its own (its closers dropped), repaired.
                let piece = raw[at..end].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ']' | '}'));
                let fixed = repair(piece);
                match fixed.filter(|fixed| is_file(&fixed.value)) {
                    Some(fixed) => kept.push(fixed.value),
                    None => {
                        let path = entry_path(&raw[at..]).map_or_else(String::new, |path| format!(" (`{path}`)"));
                        broken.push(format!(
                            "files[{index}]{path} breaks ({}) {}",
                            error_kind(&error),
                            place(raw, fault)
                        ));
                    },
                }
                match next {
                    Some(next) => at = next,
                    None => break,
                }
            },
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

/// `raw` with the fixes [`repair`] makes, and which it made.
fn relax(raw: &str) -> (String, Vec<&'static str>) {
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
                    },
                    // A cut stream's last byte: dropped.
                    None => fix(&mut fixes, "closed a cut-off string"),
                },
                b'"' if closes(bytes, i, key, stack.last().copied()) => {
                    out.push(byte);
                    last = Some((byte, out.len() - 1));
                    string = None;
                },
                b'"' => {
                    out.extend(b"\\\"");
                    fix(&mut fixes, "escaped a quote inside a string");
                },
                b'\n' => {
                    out.extend(b"\\n");
                    fix(&mut fixes, "escaped a line break inside a string");
                },
                b'\r' => {
                    out.extend(b"\\r");
                    fix(&mut fixes, "escaped a line break inside a string");
                },
                b'\t' => {
                    out.extend(b"\\t");
                    fix(&mut fixes, "escaped a tab inside a string");
                },
                control if control < 0x20 => {
                    out.extend(format!("\\u{control:04x}").bytes());
                    fix(&mut fixes, "escaped a control character inside a string");
                },
                _ => out.push(byte),
            },
            None => {
                match byte {
                    b'"' => {
                        let key = stack.last() == Some(&b'{') && matches!(last, Some((b'{' | b',', _)));
                        string = Some(key);
                    },
                    b'{' | b'[' => stack.push(byte),
                    b'}' | b']' => {
                        if let Some((b',', at)) = last {
                            out.remove(at);
                            fix(&mut fixes, "dropped a trailing comma");
                        }
                        stack.pop();
                    },
                    _ => {},
                }
                out.push(byte);
                if !byte.is_ascii_whitespace() {
                    last = Some((byte, out.len() - 1));
                }
            },
        }
        i += 1;
    }
    if string.is_some() {
        out.push(b'"');
        last = Some((b'"', out.len() - 1));
        fix(&mut fixes, "closed a cut-off string");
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
    (String::from_utf8(out).unwrap_or_default(), fixes)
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
            },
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
    fn line_breaks_trailing_commas_and_a_cut_end_are_repaired() {
        let raw = "{\"path\": \"a.py\", \"content\": \"def f():\n\treturn 1\n\",}";
        let repaired = repair(raw).unwrap();
        assert_eq!(repaired.value, json!({ "path": "a.py", "content": "def f():\n\treturn 1\n" }));
        assert_eq!(repaired.fixes, ["escaped a line break inside a string", "escaped a tab inside a string", "dropped a trailing comma"]);
        let cut = repair("{\"command\": \"cargo test\", \"timeout\": 60, \"cwd\": \"crates/a").unwrap();
        assert_eq!(cut.value, json!({ "command": "cargo test", "timeout": 60, "cwd": "crates/a" }));
        assert_eq!(cut.fixes, ["closed a cut-off string", "closed the brackets left open"]);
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
        assert!(note.starts_with("The call's JSON was broken: files[2] (`src/file2.cpp`) breaks (expected `,` or `}`) at character "), "{note}");
        assert!(note.contains("⟨here⟩ \"hi\\\", \\\"there\\\": ok"), "{note}");
        assert!(note.contains("Wrote the 5 entries that parsed (src/file0.cpp, src/file1.cpp, src/file3.cpp"), "{note}");
        // Nothing parsed: no salvage. An entry its own repair fixes runs quietly.
        assert!(salvage_files("{\"files\": [{\"path\": \"a\", \"content\": tru}]}").is_none());
        let quiet = salvage_files(&write_call(&[entry("a", "x"), "{\"path\": \"b\", \"content\": \"say \"hi\"\"}".into()])).unwrap();
        assert_eq!(quiet, (json!({ "files": [{ "path": "a", "content": "x" }, { "path": "b", "content": "say \"hi\"" }] }), None));
    }

    #[test]
    fn what_cannot_be_repaired_says_where_it_breaks() {
        let raw = Json::String("{\"command\": \"echo \"hi\" there\"}".into());
        let text = invalid("bash", &raw);
        assert!(text.starts_with("Invalid arguments for `bash`: not valid JSON (expected `,` or `}`) at character 20 of 30: …"), "{text}");
        assert!(text.contains("⟨here⟩ \"hi\\\" there\\\"}\"…"), "{text}");
        assert_eq!(invalid("bash", &json!(1)), "Invalid arguments for `bash`: expected a JSON object.");
    }
}
