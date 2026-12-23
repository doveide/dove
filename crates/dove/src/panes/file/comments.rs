//! Pure line- and block-comment toggling across languages.

use std::ops::Range;

/// The single-line comment prefix for `language`.
pub(crate) fn line_comment(language: &str) -> Option<&'static str> {
    Some(match language {
        "rust" | "c" | "cpp" | "go" | "javascript" | "typescript" | "tsx" | "jsx" | "java" | "kotlin" | "swift" | "csharp" | "zig"
        | "dart" | "scala" | "json" | "jsonc" | "php" => "//",
        "python" | "bash" | "sh" | "shell" | "toml" | "yaml" | "ruby" | "make" | "cmake" | "powershell" | "r" | "elixir" | "nix"
        | "dockerfile" | "perl" => "#",
        "lua" | "sql" | "haskell" => "--",
        "lisp" | "clojure" | "scheme" | "ini" => ";",
        _ => return None,
    })
}

/// The block comment `(open, close)` delimiters for `language`, when it has them.
pub(crate) fn block_comment(language: &str) -> Option<(&'static str, &'static str)> {
    Some(match language {
        "rust" | "c" | "cpp" | "go" | "javascript" | "typescript" | "tsx" | "jsx" | "java" | "kotlin" | "swift" | "csharp" | "dart"
        | "scala" | "css" | "scss" | "less" | "sql" | "php" | "jsonc" => ("/*", "*/"),
        "html" | "xml" | "svg" | "markdown" => ("<!--", "-->"),
        "haskell" => ("{-", "-}"),
        "lua" => ("--[[", "]]"),
        _ => return None,
    })
}

/// `lines` with a line comment put on each, at the smallest shared indent, or
/// taken off when every non-blank line already starts with `prefix`.
pub(crate) fn toggle_line_comments(lines: &[&str], prefix: &str) -> Vec<String> {
    let filled: Vec<&&str> = lines.iter().filter(|line| !line.trim().is_empty()).collect();
    let commented = !filled.is_empty() && filled.iter().all(|line| line.trim_start().starts_with(prefix));
    if commented {
        return lines
            .iter()
            .map(|line| {
                if line.trim().is_empty() {
                    return line.to_string();
                }
                let indent = line.len() - line.trim_start().len();
                let rest = &line[indent + prefix.len()..];
                format!("{}{}", &line[..indent], rest.strip_prefix(' ').unwrap_or(rest))
            })
            .collect();
    }
    // The leading whitespace every line shares, so lines indented with
    // different characters (a tab, a no-break space) are cut where they agree.
    let indent = filled.iter().fold(None::<&str>, |common, line| {
        let lead = &line[..line.len() - line.trim_start().len()];
        Some(match common {
            None => lead,
            Some(common) => {
                let shared = common
                    .char_indices()
                    .zip(lead.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(common.len().min(lead.len()), |((at, _), _)| at);
                &common[..shared]
            }
        })
    });
    let indent = indent.map_or(0, str::len);
    lines
        .iter()
        .map(|line| if line.trim().is_empty() { line.to_string() } else { format!("{}{prefix} {}", &line[..indent], &line[indent..]) })
        .collect()
}

/// Atomic buffer edit produced by [`toggle_comments_edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommentEdit {
    pub replace_range: Range<usize>,
    pub replacement: String,
    pub new_selection: Range<usize>,
}

/// Toggle block comment delimiters `(open, close)` around `sel` in `text`.
///
/// Unwraps if `sel` itself starts with `open` and ends with `close`, or if
/// `open` and `close` sit immediately outside `sel`; otherwise wraps `sel`
/// as `{open} {selected} {close}`.
pub(crate) fn toggle_block_comment(text: &str, sel: Range<usize>, open: &str, close: &str) -> CommentEdit {
    let selected = &text[sel.clone()];
    let trimmed = selected.trim();
    if trimmed.len() >= open.len() + close.len() && trimmed.starts_with(open) && trimmed.ends_with(close) {
        let lead_ws = &selected[..selected.len() - selected.trim_start().len()];
        let trail_ws = &selected[selected.trim_end().len()..];
        let inner = &trimmed[open.len()..trimmed.len() - close.len()];
        let inner = inner.strip_prefix(' ').unwrap_or(inner);
        let inner = inner.strip_suffix(' ').unwrap_or(inner);
        let replacement = format!("{lead_ws}{inner}{trail_ws}");
        let new_selection = sel.start..sel.start + replacement.len();
        return CommentEdit { replace_range: sel, replacement, new_selection };
    }

    let before = &text[..sel.start];
    let after = &text[sel.end..];
    let outer_open = before
        .strip_suffix(' ')
        .and_then(|b| b.ends_with(open).then_some(open.len() + 1))
        .or_else(|| before.ends_with(open).then_some(open.len()));
    let outer_close = after
        .strip_prefix(' ')
        .and_then(|a| a.starts_with(close).then_some(close.len() + 1))
        .or_else(|| after.starts_with(close).then_some(close.len()));
    if let (Some(open_len), Some(close_len)) = (outer_open, outer_close) {
        let replace_range = (sel.start - open_len)..(sel.end + close_len);
        let replacement = selected.to_owned();
        let new_selection = replace_range.start..replace_range.start + replacement.len();
        return CommentEdit { replace_range, replacement, new_selection };
    }

    let replacement = format!("{open} {selected} {close}");
    let new_selection = sel.start..sel.start + replacement.len();
    CommentEdit { replace_range: sel, replacement, new_selection }
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    index = index.min(s.len());
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Compute the edit to toggle comments for `selection` in `text` using
/// `language`'s line and/or block comment delimiters.
///
/// - Mid-line partial selections in a language with block comments toggle block
///   comments around the selection.
/// - Languages with only block comments (such as HTML, CSS, XML) toggle block
///   comments on the selection or current line's content.
/// - All other cases (cursor only, full-line, or multi-line selections) toggle
///   line comments across the affected lines.
pub(crate) fn toggle_comments_edit(text: &str, selection: Range<usize>, language: &str) -> Option<CommentEdit> {
    let len = text.len();
    let sel_start = floor_char_boundary(text, selection.start);
    let sel_end = floor_char_boundary(text, selection.end).max(sel_start);
    let sel = sel_start..sel_end;

    let start_line_start = text[..sel.start].rfind('\n').map_or(0, |i| i + 1);
    let start_line_end = text[sel.start..].find('\n').map_or(len, |i| sel.start + i);

    let line_prefix = line_comment(language);
    let block_delims = block_comment(language);

    let is_single_line_selection = !sel.is_empty() && sel.end <= start_line_end;
    let is_mid_line_partial = is_single_line_selection
        && (!text[start_line_start..sel.start].trim().is_empty() || !text[sel.end..start_line_end].trim().is_empty());

    // Mid-line partial selection with block comment support -> block comment.
    if is_mid_line_partial && let Some((open, close)) = block_delims {
        return Some(toggle_block_comment(text, sel, open, close));
    }

    // Block-comment-only language (e.g. HTML, CSS, XML, Markdown).
    if line_prefix.is_none() {
        let (open, close) = block_delims?;
        if !sel.is_empty() {
            return Some(toggle_block_comment(text, sel, open, close));
        }
        let line = &text[start_line_start..start_line_end];
        if line.trim().is_empty() {
            return None;
        }
        let indent = line.len() - line.trim_start().len();
        let trimmed_end = line.trim_end().len();
        let target = (start_line_start + indent)..(start_line_start + trimmed_end);
        let old_slice = &text[target.clone()];
        let mut edit = toggle_block_comment(text, target, open, close);
        // Preserve collapsed cursor on the line when starting from a bare caret,
        // adjusting for added/removed `open` delimiters and snapping to a char boundary.
        let cursor = if sel.start < edit.replace_range.start {
            sel.start
        } else {
            let rel_old = sel.start - edit.replace_range.start;
            let rel_new = if edit.replacement.len() > old_slice.len() {
                rel_old + open.len() + 1
            } else {
                let trimmed_old = old_slice.trim();
                let removed_open = open.len() + usize::from(trimmed_old[open.len()..].starts_with(' '));
                rel_old.saturating_sub(removed_open)
            };
            edit.replace_range.start + floor_char_boundary(&edit.replacement, rel_new)
        };
        edit.new_selection = cursor..cursor;
        return Some(edit);
    }

    let prefix = line_prefix?;
    let effective_end = if !sel.is_empty() && sel.end > start_line_end && text[..sel.end].ends_with('\n') { sel.end - 1 } else { sel.end };
    let end_line_end = text[effective_end..].find('\n').map_or(len, |i| effective_end + i);

    let slice = &text[start_line_start..end_line_end];
    let old: Vec<&str> = slice.split('\n').collect();
    let replacement = toggle_line_comments(&old, prefix).join("\n");
    let new_selection = if sel.is_empty() {
        let delta = replacement.len() as isize - slice.len() as isize;
        let rel = ((sel.start - start_line_start) as isize + delta).clamp(0, replacement.len() as isize) as usize;
        let caret = start_line_start + floor_char_boundary(&replacement, rel);
        caret..caret
    } else {
        start_line_start..start_line_start + replacement.len()
    };
    Some(CommentEdit { replace_range: start_line_start..end_line_end, replacement, new_selection })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edit: &CommentEdit) -> String {
        let mut out = String::with_capacity(text.len() + edit.replacement.len());
        out.push_str(&text[..edit.replace_range.start]);
        out.push_str(&edit.replacement);
        out.push_str(&text[edit.replace_range.end..]);
        out
    }

    #[test]
    fn rust_line_and_block_comments_toggle_cleanly() {
        // Bare cursor on single line -> line comment.
        let src = "    let x = foo + bar;\n    let y = 2;";
        let edit = toggle_comments_edit(src, 8..8, "rust").unwrap();
        let after = apply(src, &edit);
        assert_eq!(after, "    // let x = foo + bar;\n    let y = 2;");
        let back = toggle_comments_edit(&after, edit.new_selection.clone(), "rust").unwrap();
        assert_eq!(apply(&after, &back), src);

        // Mid-line partial selection (`foo + bar`) -> block comment.
        let start = src.find("foo + bar").unwrap();
        let end = start + "foo + bar".len();
        let edit = toggle_comments_edit(src, start..end, "rust").unwrap();
        let after = apply(src, &edit);
        assert_eq!(after, "    let x = /* foo + bar */;\n    let y = 2;");
        // Toggling again with the returned selection unwraps it.
        let back = toggle_comments_edit(&after, edit.new_selection.clone(), "rust").unwrap();
        assert_eq!(apply(&after, &back), src);
        // Selecting only the inner expression inside `/* ... */` also unwraps it.
        let inner_start = after.find("foo + bar").unwrap();
        let inner_end = inner_start + "foo + bar".len();
        let back_inner = toggle_comments_edit(&after, inner_start..inner_end, "rust").unwrap();
        assert_eq!(apply(&after, &back_inner), src);
    }

    #[test]
    fn js_ts_cpp_python_html_haskell_comments_work() {
        // JS/TS mid-line block comment
        let js = "const total = price * qty;";
        let s = js.find("price * qty").unwrap();
        let e = s + "price * qty".len();
        let edit = toggle_comments_edit(js, s..e, "typescript").unwrap();
        assert_eq!(apply(js, &edit), "const total = /* price * qty */;");

        // C++ multi-line selection -> line comments (even with trailing newline at col 0)
        let cpp = "int a = 1;\nint b = 2;\nint c = 3;\n";
        let edit = toggle_comments_edit(cpp, 0..22, "cpp").unwrap();
        let after = apply(cpp, &edit);
        assert_eq!(after, "// int a = 1;\n// int b = 2;\nint c = 3;\n");
        let back = toggle_comments_edit(&after, edit.new_selection.clone(), "cpp").unwrap();
        assert_eq!(apply(&after, &back), cpp);

        // Python has no block comment delimiters -> mid-line selection falls back to line comment
        let py = "value = compute(x, y)";
        let s = py.find("compute").unwrap();
        let edit = toggle_comments_edit(py, s..s + 7, "python").unwrap();
        assert_eq!(apply(py, &edit), "# value = compute(x, y)");

        // HTML uses <!-- ... --> for both cursor line and mid-line selection
        let html = "  <div>hello</div>";
        let edit = toggle_comments_edit(html, 4..4, "html").unwrap();
        let commented = apply(html, &edit);
        assert_eq!(commented, "  <!-- <div>hello</div> -->");
        let back = toggle_comments_edit(&commented, 4..4, "html").unwrap();
        assert_eq!(apply(&commented, &back), html);

        let s = html.find("hello").unwrap();
        let edit = toggle_comments_edit(html, s..s + 5, "html").unwrap();
        let commented_mid = apply(html, &edit);
        assert_eq!(commented_mid, "  <div><!-- hello --></div>");
        let back_mid = toggle_comments_edit(&commented_mid, edit.new_selection.clone(), "html").unwrap();
        assert_eq!(apply(&commented_mid, &back_mid), html);

        // Haskell uses {- ... -} for mid-line selection and -- for line comments
        let hs = "total = a + b";
        let s = hs.find("a + b").unwrap();
        let edit = toggle_comments_edit(hs, s..s + 5, "haskell").unwrap();
        let after = apply(hs, &edit);
        assert_eq!(after, "total = {- a + b -}");
        let back = toggle_comments_edit(&after, edit.new_selection.clone(), "haskell").unwrap();
        assert_eq!(apply(&after, &back), hs);

        let hs_line = toggle_comments_edit(hs, 0..0, "haskell").unwrap();
        assert_eq!(apply(hs, &hs_line), "-- total = a + b");
    }

    #[test]
    fn multibyte_html_block_comment_and_nbsp_line_indent_keep_valid_utf8_caret() {
        // HTML block comment with multibyte UTF-8 text: wrap and unwrap preserve char boundary & caret position.
        let html = "  <div>日本語</div>";
        let at_hon = html.find('本').unwrap();
        let wrap = toggle_comments_edit(html, at_hon..at_hon, "html").unwrap();
        let wrapped = apply(html, &wrap);
        assert_eq!(wrapped, "  <!-- <div>日本語</div> -->");
        assert!(wrapped.is_char_boundary(wrap.new_selection.start));
        assert_eq!(wrapped[wrap.new_selection.start..].chars().next(), Some('本'));

        let unwrap = toggle_comments_edit(&wrapped, wrap.new_selection.clone(), "html").unwrap();
        let unwrapped = apply(&wrapped, &unwrap);
        assert_eq!(unwrapped, html);
        assert!(unwrapped.is_char_boundary(unwrap.new_selection.start));
        assert_eq!(unwrapped[unwrap.new_selection.start..].chars().next(), Some('本'));

        // Caret inside `<!--` when unwrapping HTML with multibyte body still lands on a valid char boundary.
        let unwrap_in_delim = toggle_comments_edit(&wrapped, 4..4, "html").unwrap();
        assert!(unwrapped.is_char_boundary(unwrap_in_delim.new_selection.start));

        // Non-breaking space (`\u{00a0}`, 2 bytes) indent with caret inside `// `:
        // un-commenting must snap caret to a valid UTF-8 boundary instead of splitting `\u{00a0}`.
        let nbsp = "\u{00a0}// foo";
        let edit = toggle_comments_edit(nbsp, 4..4, "rust").unwrap();
        let after = apply(nbsp, &edit);
        assert_eq!(after, "\u{00a0}foo");
        assert!(after.is_char_boundary(edit.new_selection.start));
        assert!(after.is_char_boundary(edit.new_selection.end));
    }
}
