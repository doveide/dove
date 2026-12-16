//! Text from tool replies. A binary's strings, symbol names and section
//! names are the file's own bytes: before they reach a single-line label or
//! a listing, every control character and every invisible or
//! direction-changing character is shown as `\u{...}`, so a name cannot
//! hide text, reorder a line or break a row. Values kept for editing or
//! copying stay exact ([`raw`]).

/// The longest label, in characters.
pub const LABEL_CHARS: usize = 512;
/// The longest code or listing line, in characters.
pub const LINE_CHARS: usize = 4096;
/// The largest original value kept for copying or editing.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;

/// A label for one visual line: escaped and bounded to [`LABEL_CHARS`].
pub fn label(raw: &str) -> String {
    escaped(raw, LABEL_CHARS, false)
}

/// A line of code or of a listing: escaped and bounded to [`LINE_CHARS`].
pub fn line(raw: &str) -> String {
    escaped(raw, LINE_CHARS, false)
}

/// Text that may keep its line breaks (a note, a message).
pub fn document(raw: &str) -> String {
    escaped(raw, LINE_CHARS, true)
}

/// The original value for copying or editing, bounded to
/// [`MAX_VALUE_BYTES`] (cut values end with `…`).
pub fn raw(value: &str) -> String {
    if value.len() <= MAX_VALUE_BYTES {
        return value.to_owned();
    }
    let at = value.floor_char_boundary(MAX_VALUE_BYTES - '…'.len_utf8());
    format!("{}…", &value[..at])
}

/// A listing's shown text, and the original when the two differ, for Copy.
pub fn listing(value: &str) -> (String, Option<String>) {
    let shown = line(value);
    let original = (shown != value).then(|| raw(value));
    (shown, original)
}

/// Characters that act on a terminal or a layout, or are invisible.
fn hidden(c: char, multiline: bool) -> bool {
    (c.is_control() && !(multiline && c == '\n'))
        || matches!(c,
            '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{e000}'..='\u{f8ff}' | '\u{e0000}'..='\u{e007f}'
            | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}'
        )
}

fn escaped(raw: &str, limit: usize, multiline: bool) -> String {
    let mut out = String::with_capacity(raw.len().min(limit));
    let mut remaining = limit;
    for c in raw.chars() {
        if hidden(c, multiline) {
            let escape = c.escape_unicode();
            if escape.len() > remaining {
                out.push('…');
                break;
            }
            remaining -= escape.len();
            out.extend(escape);
        } else {
            if remaining == 0 {
                out.push('…');
                break;
            }
            remaining -= 1;
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_show_control_and_direction_characters() {
        assert_eq!(label("λ\n\u{202e}abc"), r"λ\u{a}\u{202e}abc");
        assert_eq!(label("hello::world()"), "hello::world()");
        assert_eq!(document("two\nlines\u{7}"), "two\nlines\\u{7}");
    }

    #[test]
    fn labels_are_bounded_with_their_escapes() {
        assert_eq!(label(&"π".repeat(800)), "π".repeat(LABEL_CHARS) + "…");
        let invisible = label(&"\u{2060}".repeat(1000));
        assert!(invisible.ends_with('…') && invisible.chars().count() <= LABEL_CHARS + 1);
        for c in ['\u{ad}', '\u{2064}', '\u{e0041}', '\u{e001}', '\u{f1234}', '\u{101234}'] {
            assert_eq!(label(&c.to_string()), c.escape_unicode().to_string());
        }
    }

    #[test]
    fn a_listing_keeps_the_original_only_when_it_differs() {
        assert_eq!(listing("mov eax, 1"), ("mov eax, 1".to_owned(), None));
        let (shown, original) = listing("a\u{202e}b");
        assert_eq!(shown, r"a\u{202e}b");
        assert_eq!(original.as_deref(), Some("a\u{202e}b"));
        assert!(raw(&"x".repeat(MAX_VALUE_BYTES + 10)).ends_with('…'));
    }
}
