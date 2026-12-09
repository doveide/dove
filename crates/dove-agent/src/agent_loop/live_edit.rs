//! An edit's change while its arguments still stream in: the chat shows
//! "Editing gutter.rs  +4 −1" with the change growing under it (frame
//! "Dove IDE · Code view · an agent at work") rather than a bare line until
//! the call runs. What streamed so far is closed into JSON and read the way
//! a stored edit's card is ([`crate::tools::edit::card_from_args`]).

use serde_json::Value as Json;

/// Arguments longer than this aren't read again as they stream: the chat
/// shows a dozen lines of a change.
const MAX: usize = 256 * 1024;

/// Read again at least every this many bytes, else when a line ends.
const EVERY: usize = 512;

/// Follows an edit's arguments as they stream.
#[derive(Default)]
pub(super) struct LiveEdit {
    /// How long the arguments were when they were last read.
    read: usize,
}

impl LiveEdit {
    /// The arguments so far (`json`, which `delta` just grew), closed, when
    /// they are worth showing again: a line ended in `delta`, or much came.
    pub fn args(&mut self, json: &str, delta: &str) -> Option<Json> {
        if json.len() > MAX || (!delta.contains("\\n") && json.len() < self.read + EVERY) {
            return None;
        }
        self.read = json.len();
        close(json)
    }
}

/// `partial` JSON closed: its open string ended, its open arrays and objects
/// closed; when that doesn't parse (it stopped in a key, after a `:`, in a
/// number), cut back to before its last `,` and closed there. `None`: neither
/// parses.
pub(super) fn close(partial: &str) -> Option<Json> {
    let mut open: Vec<u8> = Vec::new();
    let (mut in_string, mut escaped) = (false, false);
    // Where the last `,` was, with what was open there.
    let mut cut: Option<(usize, Vec<u8>)> = None;
    // Structural characters are ASCII: bytes are enough.
    for (at, byte) in partial.bytes().enumerate() {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => open.push(byte),
            b'}' | b']' => {
                open.pop();
            }
            b',' => cut = Some((at, open.clone())),
            _ => {}
        }
    }
    let closers = |open: &[u8]| -> String { open.iter().rev().map(|byte| if *byte == b'{' { '}' } else { ']' }).collect() };
    let mut whole = partial.to_owned();
    if in_string {
        // An escape cut short goes: a lone `\`, or a `\u` without its four digits.
        if escaped {
            whole.pop();
        } else if let Some(at) = whole.rfind("\\u").filter(|at| whole.len() - at < 6 && !whole[..*at].ends_with('\\')) {
            whole.truncate(at);
        }
        whole.push('"');
    }
    whole.push_str(&closers(&open));
    serde_json::from_str(&whole).ok().or_else(|| {
        let (at, open) = cut?;
        serde_json::from_str(&format!("{}{}", &partial[..at], closers(&open))).ok()
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{LiveEdit, close};

    #[test]
    fn arguments_cut_anywhere_close_into_what_streamed() {
        // In a string: it ends there.
        assert_eq!(
            close(r#"{"path":"a.rs","edits":[{"old":"let a","new":"let b = 1;\n    if"#),
            Some(json!({"path":"a.rs","edits":[{"old":"let a","new":"let b = 1;\n    if"}]}))
        );
        // In a key, after a `:`, in a number or a literal: back to the last `,`.
        assert_eq!(close(r#"{"path":"a.rs","edi"#), Some(json!({"path":"a.rs"})));
        assert_eq!(close(r#"{"path":"a.rs","edits":"#), Some(json!({"path":"a.rs"})));
        assert_eq!(
            close(r#"{"path":"a.rs","edits":[{"old":"x","new":"y"},{"ol"#),
            Some(json!({"path":"a.rs","edits":[{"old":"x","new":"y"}]}))
        );
        assert_eq!(close(r#"{"path":"a.rs","from":1"#), Some(json!({"path":"a.rs","from":1})));
        assert_eq!(close(r#"{"path":"a.rs","on":tr"#), Some(json!({"path":"a.rs"})));
        // An escape cut short: a lone `\`, a `\u` short of its digits; a
        // whole escaped backslash before a `u` stays.
        assert_eq!(close(r#"{"new":"a\"#), Some(json!({"new":"a"})));
        assert_eq!(close(r#"{"new":"a\u00"#), Some(json!({"new":"a"})));
        assert_eq!(close(r#"{"new":"a\\u"#), Some(json!({"new":"a\\u"})));
        assert_eq!(close(r#"{"new":"a\u00e9"#), Some(json!({"new":"aé"})));
        // Brackets and commas inside strings don't count.
        assert_eq!(close(r#"{"new":"f(a, [b], {c})"#), Some(json!({"new":"f(a, [b], {c})"})));
        assert_eq!(close(r#"{"pa"#), None);
    }

    #[test]
    fn an_edit_is_read_again_as_its_lines_end() {
        let mut live = LiveEdit::default();
        let json = r#"{"path":"a.rs","edits":[{"old":"x","new":"y\n"#;
        assert!(live.args(json, "y\\n").is_some());
        // More of a line: not yet.
        let more = format!("{json}z");
        assert!(live.args(&more, "z").is_none());
        // A long stretch without a line's end: read anyway.
        let long = format!("{more}{}", "z".repeat(600));
        assert!(live.args(&long, "zzz").is_some());
    }
}
