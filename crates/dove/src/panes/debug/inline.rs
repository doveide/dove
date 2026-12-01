//! Inline values: while paused, `name = value` at the end of the lines of
//! the function the program stopped in, for the variables in scope.
//!
//! Each variable shows once, on the first line of the function body that
//! names it (where it is usually declared or assigned), and again on the
//! line the program stopped at, so the values the next step works with are
//! next to it. The function's own line (its parameters) shows none: they
//! are in the variables list. Text inside strings and comments, and names
//! after a `.` (fields and methods), are not variables.

use std::collections::HashSet;

/// How far up the function's first line is looked for.
const MAX_FUNCTION_LINES: usize = 400;
/// Longest value shown inline.
const MAX_VALUE: usize = 48;

/// The values to show, by 0-based line: `(line, ["id = 4182", "err = nil"])`,
/// in line order. `lines` is the file, `stop` the 0-based line the frame is
/// at, `values` the frame's variables (`name`, `value`).
pub fn inline_values(lines: &[&str], stop: usize, values: &[(String, String)], language: &str) -> Vec<(usize, Vec<String>)> {
    if stop >= lines.len() || values.is_empty() {
        return Vec::new();
    }
    let lookup = |name: &str| values.iter().find(|(var, _)| var == name).map(|(_, value)| value.as_str());
    let start = function_start(lines, stop);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut shown = Vec::new();
    for (line, text) in lines.iter().enumerate().take(stop + 1).skip(start) {
        let names = identifiers(text, language);
        if line == start && start < stop {
            // The signature: its parameters count as seen.
            seen.extend(names.iter().copied().filter(|name| lookup(name).is_some()));
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut on_line: HashSet<&str> = HashSet::new();
        for name in names {
            let Some(value) = lookup(name) else { continue };
            if !on_line.insert(name) {
                continue;
            }
            let first = seen.insert(name);
            if first || line == stop {
                parts.push(format!("{name} = {}", super::model::one_line(value, MAX_VALUE)));
            }
        }
        if !parts.is_empty() {
            shown.push((line, parts));
        }
    }
    shown
}

/// The 0-based line the function around `stop` starts on: the nearest line
/// above that declares a function, else the nearest top-level line that is
/// not a closing bracket, comment or lone brace; 0 at the top of the file.
pub fn function_start(lines: &[&str], stop: usize) -> usize {
    let stop_indent = indent(lines[stop]);
    let first = stop.saturating_sub(MAX_FUNCTION_LINES);
    for line in (first..stop).rev() {
        let text = lines[line];
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let depth = indent(text);
        if depth < stop_indent && declares_function(trimmed) {
            return line;
        }
        if depth == 0 {
            let boundary = trimmed.starts_with('}') || trimmed.starts_with(')');
            let skip = trimmed.starts_with('{')
                || trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with('#')
                || trimmed.starts_with('@')
                || trimmed.starts_with("[[");
            if boundary {
                return line;
            }
            if !skip {
                return line;
            }
        }
    }
    first
}

/// Whether a line (trimmed) begins a function, method or lambda body in
/// one of the languages dove debugs.
fn declares_function(trimmed: &str) -> bool {
    const STARTS: [&str; 12] = [
        "func ",
        "fn ",
        "def ",
        "async def ",
        "function ",
        "async function ",
        "pub fn ",
        "pub(crate) fn ",
        "async fn ",
        "pub async fn ",
        "static ",
        "export function ",
    ];
    if STARTS.iter().any(|start| trimmed.starts_with(start)) {
        return true;
    }
    // C, C++, C#, Java, JS methods: `name(args) {` or `type name(args)`
    // ending the line with an opening brace and not a control statement.
    const CONTROL: [&str; 9] = ["if", "for", "while", "switch", "catch", "else", "do", "try", "return"];
    let opens = trimmed.ends_with('{') && trimmed.contains('(') && trimmed.contains(')');
    let first_word = trimmed
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default();
    opens && !CONTROL.contains(&first_word) && !trimmed.starts_with('}')
}

/// Leading whitespace width (a tab counts 4).
fn indent(text: &str) -> usize {
    text.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// The names a line mentions outside strings and comments, in order;
/// names right after a `.` (fields, methods, packages' members) are left
/// out, and so are those after `->` and `::` (C++ and Rust members).
pub fn identifiers<'a>(text: &'a str, language: &str) -> Vec<&'a str> {
    let hash_comments = matches!(language, "python" | "bash" | "ruby" | "yaml" | "toml" | "cmake");
    let bytes = text.as_bytes();
    let mut names = Vec::new();
    let mut ix = 0;
    while ix < bytes.len() {
        let b = bytes[ix];
        if b == b'/' && bytes.get(ix + 1) == Some(&b'/') && !hash_comments {
            break;
        }
        if b == b'#' && hash_comments {
            break;
        }
        if b == b'/' && bytes.get(ix + 1) == Some(&b'*') {
            match text[ix + 2..].find("*/") {
                Some(end) => {
                    ix += end + 4;
                    continue;
                }
                None => break,
            }
        }
        if b == b'"' || b == b'`' || (b == b'\'' && quote_opens(bytes, ix, language)) {
            // Skip the literal (an escaped quote stays inside it).
            let mut end = ix + 1;
            while end < bytes.len() && bytes[end] != b {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            ix = end + 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            let start = ix;
            while ix < bytes.len() && (bytes[ix].is_ascii_alphanumeric() || bytes[ix] == b'_' || bytes[ix] >= 0x80) {
                ix += 1;
            }
            let member = text[..start].trim_end();
            // `a->b` is a member in C and C++; Rust's `-> T` (spaced) is a return type.
            let arrow = text[..start].ends_with("->") || (member.ends_with("->") && matches!(language, "c" | "cpp"));
            let after_member = member.ends_with('.') || arrow || member.ends_with("::");
            if !after_member && text.is_char_boundary(start) && text.is_char_boundary(ix) {
                names.push(&text[start..ix]);
            }
            continue;
        }
        ix += 1;
    }
    names
}

/// Whether the `'` at `ix` opens a literal. In Python and JavaScript any
/// quote does; in C-like languages and Rust only a char literal does
/// (`'c'`, `'\n'`), so a Rust lifetime (`'a`) is not one.
fn quote_opens(bytes: &[u8], ix: usize, language: &str) -> bool {
    if matches!(language, "python" | "javascript" | "typescript" | "tsx" | "bash" | "ruby") {
        return true;
    }
    match bytes.get(ix + 1) {
        Some(b'\\') => bytes[ix + 2..].iter().take(8).any(|&b| b == b'\''),
        Some(_) => bytes.get(ix + 2) == Some(&b'\''),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    /// The frame's handler.go, lines 12 to 31.
    const HANDLER: &str = r#"package api

// GetOrder returns one order as JSON.
func (h *Handler) GetOrder(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.Atoi(r.PathValue("id"))
	if err != nil {
		http.Error(w, "bad id", http.StatusBadRequest)
		return
	}
	order, err := h.store.Order(r.Context(), id)
	if err != nil {
		h.log.Warn("order lookup", "id", id, "err", err)
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	writeJSON(w, order)
}"#;

    fn vars(names: &[(&str, &str)]) -> Vec<(String, String)> {
        names.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    #[test]
    fn the_frames_values() {
        let lines: Vec<&str> = HANDLER.lines().collect();
        // Stopped on `if err != nil {` after the store lookup (line 10).
        let values = vars(&[
            ("id", "4182"),
            ("err", "sql: no rows in result set"),
            ("order", "nil"),
            ("w", "net/http.ResponseWriter(*net/http.response)"),
            ("r", "*net/http.Request {Method: \"GET\"}"),
            ("h", "*api.Handler {store: …}"),
        ]);
        assert_eq!(function_start(&lines, 10), 3);
        let shown = inline_values(&lines, 10, &values, "go");
        assert_eq!(
            shown,
            vec![
                (4, vec!["id = 4182".to_owned(), "err = sql: no rows in result set".to_owned()]),
                (9, vec!["order = nil".to_owned()]),
                (10, vec!["err = sql: no rows in result set".to_owned()]),
            ]
        );
    }

    #[test]
    fn c_functions_and_comments() {
        let source = "int helper(int x) {\n    return x;\n}\n\nint main() {\n    int count = 3; // count it\n    const char *name = \"count\";\n    count += 1;\n    return count;\n}";
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(function_start(&lines, 7), 4);
        let values = vars(&[("count", "4"), ("name", "0x0040 \"count\""), ("x", "1")]);
        let shown = inline_values(&lines, 7, &values, "cpp");
        assert_eq!(
            shown,
            vec![
                (5, vec!["count = 4".to_owned()]),
                (6, vec!["name = 0x0040 \"count\"".to_owned()]),
                (7, vec!["count = 4".to_owned()]),
            ]
        );
    }

    #[test]
    fn python_methods_and_hash_comments() {
        let source = "class Cart:\n    def total(self, tax):\n        items = self.items  # items here\n        s = sum(items)\n        return s * tax";
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(function_start(&lines, 4), 1);
        let values = vars(&[("self", "<Cart>"), ("tax", "1.2"), ("items", "[1, 2]"), ("s", "3")]);
        let shown = inline_values(&lines, 4, &values, "python");
        assert_eq!(
            shown,
            vec![
                (2, vec!["items = [1, 2]".to_owned()]),
                (3, vec!["s = 3".to_owned()]),
                // The stopped line shows everything it names, parameters too.
                (4, vec!["s = 3".to_owned(), "tax = 1.2".to_owned()]),
            ]
        );
    }

    #[test]
    fn identifiers_skip_members_strings_and_lifetimes() {
        assert_eq!(identifiers("a.b->c::d e", "cpp"), vec!["a", "e"]);
        assert_eq!(identifiers(r#"x := "y \" z" + w"#, "go"), vec!["x", "w"]);
        assert_eq!(identifiers("fn f<'a>(v: &'a str) -> char { 'c' }", "rust"), vec!["fn", "f", "a", "v", "a", "str", "char"]);
        assert_eq!(identifiers("a /* b */ c // d", "c"), vec!["a", "c"]);
    }
}
