//! JSON with comments, as OpenCode reads its `opencode.json` and
//! `opencode.jsonc`: `//` and `/* */` comments and trailing commas in objects
//! and arrays. `zword-mcp setup` parses a file into a tree of byte spans and
//! inserts or replaces one member in place, so every comment, every other
//! member and the file's layout stay as they are.
//!
//! The parser refuses what it does not read exactly: an object with the same
//! key twice, a byte order mark, an unterminated comment or string, and
//! anything after the top-level value. Callers re-parse the edited text and
//! compare it with the intended document before they write it.

use anyhow::{Result, bail};
use serde_json::{Map, Value};

#[cfg(test)]
thread_local! {
    static KEY_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One parsed value and the bytes it spans.
#[derive(Debug)]
pub struct Node {
    pub start: usize,
    /// One past the value's last byte.
    pub end: usize,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Kind {
    Object(Object),
    Array(Vec<Node>),
    /// A string, number, `true`, `false` or `null`, already decoded.
    Scalar(Value),
}

#[derive(Debug)]
pub struct Object {
    pub members: Vec<Member>,
    /// Offset of the closing `}`.
    pub close: usize,
    /// Offset of a comma after the last member, which JSONC allows.
    pub trailing_comma: Option<usize>,
}

#[derive(Debug)]
pub struct Member {
    pub key: String,
    /// Offset of the key's opening quote.
    pub key_start: usize,
    pub value: Node,
}

impl Object {
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.members
            .iter()
            .find(|member| member.key == key)
            .map(|member| &member.value)
    }
}

impl Node {
    pub fn as_object(&self) -> Option<&Object> {
        match &self.kind {
            Kind::Object(object) => Some(object),
            _ => None,
        }
    }

    /// The value the text means, comments and trailing commas left out.
    pub fn value(&self) -> Value {
        match &self.kind {
            Kind::Object(object) => Value::Object(
                object
                    .members
                    .iter()
                    .map(|member| (member.key.clone(), member.value.value()))
                    .collect::<Map<_, _>>(),
            ),
            Kind::Array(items) => Value::Array(items.iter().map(Node::value).collect()),
            Kind::Scalar(value) => value.clone(),
        }
    }
}

/// Parse a whole document.
pub fn parse(text: &str) -> Result<Node> {
    if text.starts_with('\u{feff}') {
        bail!("it starts with a byte order mark");
    }
    let mut parser = Parser {
        bytes: text.as_bytes(),
        text,
        at: 0,
        depth: 0,
    };
    parser.skip()?;
    let node = parser.value()?;
    parser.skip()?;
    if parser.at != parser.bytes.len() {
        bail!("unexpected text at byte {}", parser.at);
    }
    Ok(node)
}

/// Nesting deeper than this is refused rather than risking the stack.
const MAX_DEPTH: usize = 256;

struct Parser<'a> {
    bytes: &'a [u8],
    text: &'a str,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// Skip white space and comments.
    fn skip(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.at += 1,
                Some(b'/') if self.bytes.get(self.at + 1) == Some(&b'/') => {
                    while let Some(byte) = self.peek() {
                        if byte == b'\n' {
                            break;
                        }
                        self.at += 1;
                    }
                }
                Some(b'/') if self.bytes.get(self.at + 1) == Some(&b'*') => {
                    let start = self.at;
                    match self.text[self.at + 2..].find("*/") {
                        Some(offset) => self.at += 2 + offset + 2,
                        None => bail!("the comment at byte {start} is not closed"),
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn value(&mut self) -> Result<Node> {
        let start = self.at;
        let kind = match self.peek() {
            Some(b'{') => Kind::Object(self.nested(Self::object)?),
            Some(b'[') => Kind::Array(self.nested(Self::array)?),
            Some(b'"') => Kind::Scalar(Value::String(self.string()?)),
            Some(b'-' | b'0'..=b'9' | b't' | b'f' | b'n') => {
                while let Some(byte) = self.peek() {
                    if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'+' | b'.') {
                        self.at += 1;
                    } else {
                        break;
                    }
                }
                let token = &self.text[start..self.at];
                match serde_json::from_str::<Value>(token) {
                    Ok(value) => Kind::Scalar(value),
                    Err(_) => bail!("{token:?} at byte {start} is not a JSON value"),
                }
            }
            Some(_) => bail!("unexpected character at byte {start}"),
            None => bail!("the document ends where a value was expected"),
        };
        Ok(Node {
            start,
            end: self.at,
            kind,
        })
    }

    fn nested<T>(&mut self, parse: fn(&mut Self) -> Result<T>) -> Result<T> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("values are nested more than {MAX_DEPTH} deep");
        }
        let parsed = parse(self);
        self.depth -= 1;
        parsed
    }

    fn string(&mut self) -> Result<String> {
        let start = self.at;
        self.at += 1;
        loop {
            match self.peek() {
                Some(b'"') => break,
                Some(b'\\') => self.at += 2,
                Some(_) => self.at += 1,
                None => bail!("the string at byte {start} is not closed"),
            }
        }
        self.at += 1;
        match serde_json::from_str::<String>(&self.text[start..self.at]) {
            Ok(string) => Ok(string),
            Err(error) => bail!("the string at byte {start} is not valid JSON ({error})"),
        }
    }

    fn object(&mut self) -> Result<Object> {
        self.at += 1;
        let mut members: Vec<Member> = Vec::new();
        let mut keys = std::collections::HashSet::new();
        let mut trailing_comma = None;
        loop {
            self.skip()?;
            match self.peek() {
                Some(b'}') => break,
                Some(b'"') if members.is_empty() || trailing_comma.is_some() => {}
                Some(_) if !members.is_empty() && trailing_comma.is_none() => {
                    bail!("expected , or }} at byte {}", self.at)
                }
                Some(_) => bail!("expected a key at byte {}", self.at),
                None => bail!("an object is not closed"),
            }
            let key_start = self.at;
            let key = self.string()?;
            #[cfg(test)]
            KEY_CHECKS.set(KEY_CHECKS.get() + 1);
            if !keys.insert(key.clone()) {
                bail!("the key {key:?} appears twice in one object (byte {key_start})");
            }
            self.skip()?;
            if self.peek() != Some(b':') {
                bail!("expected : at byte {}", self.at);
            }
            self.at += 1;
            self.skip()?;
            let value = self.value()?;
            members.push(Member {
                key,
                key_start,
                value,
            });
            self.skip()?;
            trailing_comma = None;
            if self.peek() == Some(b',') {
                trailing_comma = Some(self.at);
                self.at += 1;
            }
        }
        let close = self.at;
        self.at += 1;
        Ok(Object {
            members,
            close,
            trailing_comma,
        })
    }

    fn array(&mut self) -> Result<Vec<Node>> {
        self.at += 1;
        let mut items = Vec::new();
        let mut separated = true;
        loop {
            self.skip()?;
            match self.peek() {
                Some(b']') => break,
                Some(_) if separated => {}
                Some(_) => bail!("expected , or ] at byte {}", self.at),
                None => bail!("an array is not closed"),
            }
            items.push(self.value()?);
            self.skip()?;
            separated = self.peek() == Some(b',');
            if separated {
                self.at += 1;
            }
        }
        self.at += 1;
        Ok(items)
    }
}

/// One replacement of the bytes `start..end`.
#[derive(Debug, Clone)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// `text` with non-overlapping `edits` applied.
pub fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|edit| edit.start);
    let mut out = String::with_capacity(text.len() + 256);
    let mut at = 0;
    for edit in edits {
        out.push_str(&text[at..edit.start]);
        out.push_str(&edit.text);
        at = edit.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The white space that starts the line holding `offset`, when only white
/// space comes before `offset` on it.
fn line_indent(text: &str, offset: usize) -> Option<&str> {
    let before = &text[line_start(text, offset)..offset];
    before
        .bytes()
        .all(|byte| byte == b' ' || byte == b'\t')
        .then_some(before)
}

fn line_start(text: &str, offset: usize) -> usize {
    text[..offset].rfind('\n').map_or(0, |newline| newline + 1)
}

/// The white space that starts the line holding `offset`, whatever follows.
fn line_lead(text: &str, offset: usize) -> &str {
    let start = line_start(text, offset);
    let line = &text[start..offset];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The indentation step of the document: that of the root's first member,
/// or two spaces.
pub fn indent_unit(text: &str, root: &Node) -> String {
    root.as_object()
        .and_then(|object| object.members.first())
        .and_then(|member| line_indent(text, member.key_start))
        .filter(|indent| !indent.is_empty())
        .unwrap_or("  ")
        .to_owned()
}

/// `value` as indented JSON whose lines after the first start with `base`.
pub fn render(value: &Value, base: &str, unit: &str) -> String {
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    serde::Serialize::serialize(value, &mut serializer).expect("a JSON value serializes");
    String::from_utf8(bytes)
        .expect("JSON is UTF-8")
        .replace('\n', &format!("\n{base}"))
}

/// The edits that add the member `key: value` at the end of `object`,
/// keeping its comments, its layout and a trailing comma if it has one.
pub fn insert_member(
    text: &str,
    object_node: &Node,
    key: &str,
    value: &Value,
    unit: &str,
) -> Vec<Edit> {
    let object = object_node
        .as_object()
        .expect("insert_member is given an object");
    let key_text = serde_json::to_string(key).expect("a string serializes");
    let Some(last) = object.members.last() else {
        // `{}` or `{ /* comment */ }`: open a new line inside it.
        let outer = line_lead(text, object_node.start);
        let inner = format!("{outer}{unit}");
        let member = format!("{key_text}: {}", render(value, &inner, unit));
        return vec![Edit {
            start: object.close,
            end: object.close,
            text: format!("\n{inner}{member}\n{outer}"),
        }];
    };
    match line_indent(text, last.key_start) {
        // Members on their own lines: a new line for this one too, before
        // the closing brace.
        Some(indent) => {
            let member = format!("{key_text}: {}", render(value, indent, unit));
            let mut edits = Vec::new();
            let comma = if object.trailing_comma.is_some() {
                ","
            } else {
                edits.push(Edit {
                    start: last.value.end,
                    end: last.value.end,
                    text: ",".to_owned(),
                });
                ""
            };
            match line_indent(text, object.close) {
                Some(close_indent) => {
                    let line_start = object.close - close_indent.len();
                    edits.push(Edit {
                        start: line_start,
                        end: line_start,
                        text: format!("{indent}{member}{comma}\n"),
                    });
                }
                None => {
                    let close_indent = line_lead(text, object_node.start);
                    edits.push(Edit {
                        start: object.close,
                        end: object.close,
                        text: format!("\n{indent}{member}{comma}\n{close_indent}"),
                    });
                }
            }
            edits
        }
        // A one-line object: stay on its line.
        None => {
            let compact = serde_json::to_string(value).expect("a JSON value serializes");
            match object.trailing_comma {
                Some(comma) => vec![Edit {
                    start: comma + 1,
                    end: comma + 1,
                    text: format!(" {key_text}: {compact},"),
                }],
                None => vec![Edit {
                    start: last.value.end,
                    end: last.value.end,
                    text: format!(", {key_text}: {compact}"),
                }],
            }
        }
    }
}

/// The edit that replaces the value of `member` with `value`.
pub fn replace_value(text: &str, member: &Member, value: &Value, unit: &str) -> Edit {
    let base = line_lead(text, member.key_start);
    Edit {
        start: member.value.start,
        end: member.value.end,
        text: render(value, base, unit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn comments_and_trailing_commas_are_read() {
        let text =
            "// head\n{\n  /* a */ \"a\": [1, 2,], // tail\n  \"b\": {\"c\": \"/*not*/\",},\n}\n";
        let root = parse(text).unwrap();
        assert_eq!(root.value(), json!({"a": [1, 2], "b": {"c": "/*not*/"}}));
    }

    #[test]
    fn what_is_not_read_exactly_is_refused() {
        for bad in [
            "{\"a\": 1, \"a\": 2}",
            "\u{feff}{}",
            "{ /* open",
            "{\"a\": 1 \"b\": 2}",
            "{\"a\": 1,,}",
            "[1 2]",
            "{} {}",
            "{\"a\": tru}",
            "{\"a\": \"x}",
            "{\"a\": 01}",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn duplicate_checks_scale_with_members_and_compare_decoded_keys() {
        let mut text = String::from("{");
        for i in 0..512 {
            text.push_str(&format!(r#""field{i}":0,"#));
        }
        text.push_str(r#""nested":{"field0":1},"field\u0030":2}"#);
        KEY_CHECKS.set(0);
        let error = parse(&text).unwrap_err().to_string();
        assert!(
            error.contains("field0") && error.contains("appears twice"),
            "{error}"
        );
        assert!(KEY_CHECKS.get() <= 515);
    }

    #[test]
    fn a_member_is_added_where_the_object_ends() {
        let cases = [
            // Multi-line, no trailing comma, a comment after the last member.
            (
                "{\n  \"a\": 1 // one\n}\n",
                "{\n  \"a\": 1, // one\n  \"k\": {\n    \"x\": [\n      \"y\"\n    ]\n  }\n}\n",
            ),
            // A trailing comma is kept as the file's style.
            (
                "{\n\t\"a\": 1,\n}",
                "{\n\t\"a\": 1,\n\t\"k\": {\n\t\t\"x\": [\n\t\t\t\"y\"\n\t\t]\n\t},\n}",
            ),
            // Empty, with a comment inside.
            (
                "{ /* nothing yet */ }",
                "{ /* nothing yet */ \n  \"k\": {\n    \"x\": [\n      \"y\"\n    ]\n  }\n}",
            ),
            // One line.
            ("{\"a\": 1}", "{\"a\": 1, \"k\": {\"x\":[\"y\"]}}"),
            // The closing brace shares the last member's line.
            (
                "{\n  \"a\": 1}",
                "{\n  \"a\": 1,\n  \"k\": {\n    \"x\": [\n      \"y\"\n    ]\n  }\n}",
            ),
        ];
        for (before, after) in cases {
            let root = parse(before).unwrap();
            let unit = indent_unit(before, &root);
            let edits = insert_member(before, &root, "k", &json!({"x": ["y"]}), &unit);
            let edited = apply(before, edits);
            assert_eq!(edited, after);
            let mut expected = root.value();
            expected["k"] = json!({"x": ["y"]});
            assert_eq!(parse(&edited).unwrap().value(), expected);
        }
    }

    /// An empty object nested in an indented line opens at that line's
    /// indentation.
    #[test]
    fn a_member_is_added_to_a_nested_empty_object() {
        let text = "{\n  \"mcp\": {}\n}\n";
        let root = parse(text).unwrap();
        let mcp = root.as_object().unwrap().get("mcp").unwrap();
        let edits = insert_member(text, mcp, "servers", &json!({"z": 1}), "  ");
        assert_eq!(
            apply(text, edits),
            "{\n  \"mcp\": {\n    \"servers\": {\n      \"z\": 1\n    }\n  }\n}\n"
        );
    }

    #[test]
    fn a_value_is_replaced_in_place() {
        let text = "{\n  // keep\n  \"k\": {\"old\": true}, /* keep */\n  \"z\": 0\n}";
        let root = parse(text).unwrap();
        let object = root.as_object().unwrap();
        let member = &object.members[0];
        let edit = replace_value(text, member, &json!({"new": 1}), "  ");
        assert_eq!(
            apply(text, vec![edit]),
            "{\n  // keep\n  \"k\": {\n    \"new\": 1\n  }, /* keep */\n  \"z\": 0\n}"
        );
    }
}
