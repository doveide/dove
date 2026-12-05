//! A server's edits for an open document (formatting, a rename, a code
//! action) as one replacement, so they undo in one step, and what a rename
//! starts from.
//!
//! A server's edits all name positions in the text as it was. They are
//! applied to a copy of it, and the editor gets the one replacement that
//! makes the difference.

use std::ops::Range;

use dove_lsp::{PositionEncoding, lsp_types as lsp};
use gpui_kit::component::input::{Rope, RopeExt as _};

use super::{byte_offset, lsp_position};

/// `edits` (byte ranges in `text`, in any order) in the order they apply:
/// by start, inserts at one place in the order they came. An edit starting
/// inside the one before it (servers must not send those) starts where
/// that one ends.
fn in_order<'a>(text: &str, edits: &[(Range<usize>, &'a str)]) -> Vec<(Range<usize>, &'a str)> {
    let mut ordered: Vec<(usize, Range<usize>, &str)> = edits
        .iter()
        .enumerate()
        .map(|(ix, (range, new_text))| {
            let start = floor_boundary(text, range.start);
            (ix, start..floor_boundary(text, range.end).max(start), *new_text)
        })
        .collect();
    ordered.sort_by(|a, b| a.1.start.cmp(&b.1.start).then(a.0.cmp(&b.0)));
    let mut end = 0;
    ordered
        .into_iter()
        .map(|(_, range, new_text)| {
            let start = range.start.max(end);
            end = range.end.max(start);
            (start..end, new_text)
        })
        .collect()
}

/// `offset`, or the nearest character boundary of `text` before it.
fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// `text` with `edits` applied (byte ranges in `text`, in any order).
pub(super) fn applied(text: &str, edits: &[(Range<usize>, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, new_text) in in_order(text, edits) {
        out.push_str(&text[at..range.start]);
        out.push_str(new_text);
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The one replacement that changes `text` as `edits` together do: the
/// byte range of `text` that differs and what goes there. `None` when the
/// edits change nothing.
pub(super) fn merged(text: &str, edits: &[(Range<usize>, &str)]) -> Option<(Range<usize>, String)> {
    let after = applied(text, edits);
    if after == text {
        return None;
    }
    let prefix = text
        .char_indices()
        .zip(after.chars())
        .find(|((_, a), b)| a != b)
        .map_or(text.len().min(after.len()), |((at, _), _)| at);
    let suffix: usize = text[prefix..]
        .chars()
        .rev()
        .zip(after[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    Some((prefix..text.len() - suffix, after[prefix..after.len() - suffix].to_owned()))
}

/// Where a caret at byte `offset` of the text is once `edits` (byte ranges
/// in that text) are applied: moved along by the edits before it, and to
/// the same distance into the new text (at most its end) of an edit around
/// it.
pub(super) fn moved(text: &str, offset: usize, edits: &[(Range<usize>, &str)]) -> usize {
    let mut delta = 0isize;
    for (range, new_text) in in_order(text, edits) {
        if range.end <= offset {
            delta += new_text.len() as isize - range.len() as isize;
        } else if range.start < offset {
            let inside = floor_boundary(new_text, offset - range.start);
            return (range.start as isize + delta) as usize + inside;
        } else {
            break;
        }
    }
    (offset as isize + delta) as usize
}

/// A server's `edits` as byte ranges in `rope`.
pub(super) fn byte_edits<'a>(
    rope: &Rope,
    edits: &'a [lsp::TextEdit],
    encoding: PositionEncoding,
) -> Vec<(Range<usize>, &'a str)> {
    edits
        .iter()
        .map(|edit| {
            let start = byte_offset(rope, edit.range.start, encoding);
            let end = byte_offset(rope, edit.range.end, encoding).max(start);
            (start..end, edit.new_text.as_str())
        })
        .collect()
}

/// How many files a workspace edit changes, creates, renames or deletes.
pub(super) fn files_in(edit: &lsp::WorkspaceEdit) -> usize {
    let mut uris: Vec<&str> = Vec::new();
    match &edit.document_changes {
        Some(lsp::DocumentChanges::Edits(edits)) => uris.extend(edits.iter().map(|edit| edit.text_document.uri.as_str())),
        Some(lsp::DocumentChanges::Operations(operations)) => {
            uris.extend(operations.iter().map(|operation| match operation {
                lsp::DocumentChangeOperation::Edit(edit) => edit.text_document.uri.as_str(),
                lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Create(create)) => create.uri.as_str(),
                lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(rename)) => rename.new_uri.as_str(),
                lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Delete(delete)) => delete.uri.as_str(),
            }));
        }
        None => uris.extend(edit.changes.iter().flatten().map(|(uri, _)| uri.as_str())),
    }
    uris.sort_unstable();
    uris.dedup();
    uris.len()
}

/// What a rename renames: the symbol's bytes in the text, and the name the
/// input starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameTarget {
    pub range: Range<usize>,
    pub name: String,
}

/// What a rename at byte `offset` of `rope` starts from. `prepared` is the
/// server's `textDocument/prepareRename` answer (`Some(None)`: nothing
/// there can be renamed), `None` from a server that has no such request:
/// then, and when the server leaves it to the editor (`defaultBehavior`),
/// the word at the cursor.
pub(super) fn rename_target(
    rope: &Rope,
    offset: usize,
    encoding: PositionEncoding,
    prepared: Option<Option<lsp::PrepareRenameResponse>>,
) -> Option<RenameTarget> {
    let bytes = |range: lsp::Range| {
        let start = byte_offset(rope, range.start, encoding);
        start..byte_offset(rope, range.end, encoding).max(start)
    };
    let word = || {
        // The cursor may sit right after the word's last character.
        let range = rope.word_range(offset).or_else(|| rope.word_range(offset.checked_sub(1)?))?;
        Some(RenameTarget { name: rope.slice(range.clone()).to_string(), range })
    };
    match prepared {
        None | Some(Some(lsp::PrepareRenameResponse::DefaultBehavior { default_behavior: true })) => word(),
        Some(None) | Some(Some(lsp::PrepareRenameResponse::DefaultBehavior { default_behavior: false })) => None,
        Some(Some(lsp::PrepareRenameResponse::Range(range))) => {
            let range = bytes(range);
            (!range.is_empty()).then(|| RenameTarget { name: rope.slice(range.clone()).to_string(), range })
        }
        Some(Some(lsp::PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })) => {
            Some(RenameTarget { range: bytes(range), name: placeholder })
        }
    }
}

/// The position a rename of `target` is asked at: its start, which is in
/// the symbol wherever in or after it the cursor was.
pub(super) fn rename_position(rope: &Rope, target: &RenameTarget, encoding: PositionEncoding) -> lsp::Position {
    lsp_position(rope, target.range.start, encoding)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(a: (u32, u32), b: (u32, u32)) -> lsp::Range {
        lsp::Range::new(lsp::Position::new(a.0, a.1), lsp::Position::new(b.0, b.1))
    }

    fn edit(a: (u32, u32), b: (u32, u32), text: &str) -> lsp::TextEdit {
        lsp::TextEdit::new(range(a, b), text.into())
    }

    /// `text` after the server's `edits`, applied the way an open editor
    /// gets them: as the one merged replacement.
    fn format(text: &str, edits: &[lsp::TextEdit], encoding: PositionEncoding) -> String {
        let rope = Rope::from(text);
        let edits = byte_edits(&rope, edits, encoding);
        let mut out = text.to_owned();
        if let Some((range, new_text)) = merged(text, &edits) {
            assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
            out.replace_range(range, &new_text);
        }
        assert_eq!(out, applied(text, &edits));
        out
    }

    #[test]
    fn edits_apply_against_the_original_positions_in_any_order() {
        let text = "fn main() {\nlet a = 1;\n      let b = 2;\n}\n";
        // As a formatter answers: several edits, each in the original text,
        // here last first and with one in the middle.
        let edits = [
            edit((2, 0), (2, 6), "    "),
            edit((0, 0), (0, 0), "// formatted\n"),
            edit((1, 0), (1, 0), "    "),
        ];
        assert_eq!(
            format(text, &edits, PositionEncoding::Utf16),
            "// formatted\nfn main() {\n    let a = 1;\n    let b = 2;\n}\n"
        );
        // The same edits in document order give the same text.
        let mut ordered = edits.to_vec();
        ordered.sort_by_key(|edit| edit.range.start);
        assert_eq!(format(text, &ordered, PositionEncoding::Utf16), format(text, &edits, PositionEncoding::Utf16));
    }

    #[test]
    fn inserts_at_one_place_keep_their_order() {
        let edits = [edit((0, 0), (0, 0), "a"), edit((0, 0), (0, 0), "b"), edit((0, 1), (0, 1), "!")];
        assert_eq!(format("x", &edits, PositionEncoding::Utf8), "abx!");
    }

    #[test]
    fn overlapping_edits_do_not_eat_each_others_text() {
        // The second starts inside the first: it starts where the first ends.
        let edits = [edit((0, 0), (0, 4), "ONE "), edit((0, 2), (0, 7), "two")];
        assert_eq!(format("one two three", &edits, PositionEncoding::Utf8), "ONE two three");
        // An edit past the end of the text lands at its end.
        assert_eq!(format("a\n", &[edit((9, 0), (9, 4), "b\n")], PositionEncoding::Utf8), "a\nb\n");
    }

    #[test]
    fn utf16_columns_count_surrogate_pairs() {
        // '😀' is two UTF-16 units and four bytes; 'é' one unit, two bytes.
        let text = "let s = \"😀é\";  // x\n";
        let edits = [edit((0, 14), (0, 16), " "), edit((0, 9), (0, 11), "🙂")];
        assert_eq!(format(text, &edits, PositionEncoding::Utf16), "let s = \"🙂é\"; // x\n");
        // The same edit in UTF-8 columns.
        let edits = [edit((0, 17), (0, 19), " ")];
        assert_eq!(format(text, &edits, PositionEncoding::Utf8), "let s = \"😀é\"; // x\n");
    }

    #[test]
    fn the_merged_replacement_is_the_part_that_differs() {
        let text = "aé = 1;\nbb  = 2;\ncc = 3;\n";
        let edits = [(1..3, "ö"), (11..13, " ")];
        let (range, new_text) = merged(text, &edits).unwrap();
        assert_eq!((range, new_text.as_str()), (1.."aé = 1;\nbb ".len(), "ö = 1;\nbb"));
        // Nothing to change: no replacement, also for edits that put back
        // what is there.
        assert_eq!(merged(text, &[]), None);
        assert_eq!(merged(text, &[(1..3, "é")]), None);
        // One character for another of the same length in bytes.
        assert_eq!(merged("aéz", &[(1..3, "ö")]), Some((1..3, "ö".to_owned())));
        // A pure insertion and a pure deletion.
        assert_eq!(merged("ab", &[(1..1, "é")]), Some((1..1, "é".to_owned())));
        assert_eq!(merged("aéb", &[(1..3, "")]), Some((1..3, String::new())));
    }

    #[test]
    fn the_caret_moves_with_the_edits_before_it() {
        let text = "fn main() {\nlet a = 1;\n      let b = 2;\n}\n";
        let rope = Rope::from(text);
        let edits = [edit((2, 0), (2, 6), "    "), edit((1, 0), (1, 0), "    ")];
        let edits = byte_edits(&rope, &edits, PositionEncoding::Utf8);
        let after = applied(text, &edits);
        let caret = |find: &str| moved(text, text.find(find).unwrap(), &edits);
        // Before every edit: where it was.
        assert_eq!(caret("main"), after.find("main").unwrap());
        // After one or both: on the same character.
        assert_eq!(caret("a = 1"), after.find("a = 1").unwrap());
        assert_eq!(caret("b = 2"), after.find("b = 2").unwrap());
        // Inside the replaced indentation: as far into the new one, at most its end.
        let inside = text.find("      let b").unwrap();
        let line = after.find("    let b").unwrap();
        assert_eq!(moved(text, inside + 2, &edits), line + 2);
        assert_eq!(moved(text, inside + 5, &edits), line + 4);
    }

    #[test]
    fn a_workspace_edit_counts_its_files_once() {
        let uri = |name: &str| -> lsp::Uri { format!("file:///p/{name}").parse().unwrap() };
        let one = lsp::TextEdit::new(range((0, 0), (0, 1)), "x".into());
        let changes = lsp::WorkspaceEdit {
            changes: Some([(uri("a.rs"), vec![one.clone(), one.clone()]), (uri("b.rs"), vec![one.clone()])].into()),
            ..Default::default()
        };
        assert_eq!(files_in(&changes), 2);
        let file = |name: &str| lsp::TextDocumentEdit {
            text_document: lsp::OptionalVersionedTextDocumentIdentifier { uri: uri(name), version: None },
            edits: vec![lsp::OneOf::Left(one.clone())],
        };
        let documents = lsp::WorkspaceEdit {
            document_changes: Some(lsp::DocumentChanges::Edits(vec![file("a.rs"), file("b.rs"), file("a.rs")])),
            ..Default::default()
        };
        assert_eq!(files_in(&documents), 2);
        assert_eq!(files_in(&lsp::WorkspaceEdit::default()), 0);
    }

    #[test]
    fn rename_starts_from_what_the_server_prepared() {
        // "naïve" has a two-byte 'ï'; the symbol follows a four-byte '😀'.
        let rope = Rope::from("let 😀 = 1;\nlet naïve_sum = total;\n");
        let line = "let 😀 = 1;\n".len();
        let symbol = line + 4..line + 4 + "naïve_sum".len();
        let cursor = symbol.start + 3;

        // A range in UTF-16 columns: the text there is the name.
        let prepared = lsp::PrepareRenameResponse::Range(range((1, 4), (1, 13)));
        let target = rename_target(&rope, cursor, PositionEncoding::Utf16, Some(Some(prepared))).unwrap();
        assert_eq!(target, RenameTarget { range: symbol.clone(), name: "naïve_sum".into() });
        // The same range in UTF-8 columns is one byte longer.
        let prepared = lsp::PrepareRenameResponse::Range(range((1, 4), (1, 14)));
        let target = rename_target(&rope, cursor, PositionEncoding::Utf8, Some(Some(prepared))).unwrap();
        assert_eq!(target.range, symbol);
        assert_eq!(rename_position(&rope, &target, PositionEncoding::Utf16), lsp::Position::new(1, 4));

        // A placeholder is the name, whatever the text says.
        let prepared = lsp::PrepareRenameResponse::RangeWithPlaceholder {
            range: range((1, 4), (1, 13)),
            placeholder: "sum".into(),
        };
        let target = rename_target(&rope, cursor, PositionEncoding::Utf16, Some(Some(prepared))).unwrap();
        assert_eq!(target, RenameTarget { range: symbol.clone(), name: "sum".into() });

        // Left to the editor, or no prepare at all: the word at the cursor,
        // also with the cursor right after it.
        let default = lsp::PrepareRenameResponse::DefaultBehavior { default_behavior: true };
        let word = RenameTarget { range: symbol.clone(), name: "naïve_sum".into() };
        assert_eq!(rename_target(&rope, cursor, PositionEncoding::Utf16, Some(Some(default))), Some(word.clone()));
        assert_eq!(rename_target(&rope, cursor, PositionEncoding::Utf16, None), Some(word.clone()));
        assert_eq!(rename_target(&rope, symbol.end, PositionEncoding::Utf16, None), Some(word));

        // Nothing to rename: the server said so, or there is no word.
        assert_eq!(rename_target(&rope, cursor, PositionEncoding::Utf16, Some(None)), None);
        let refused = lsp::PrepareRenameResponse::DefaultBehavior { default_behavior: false };
        assert_eq!(rename_target(&rope, cursor, PositionEncoding::Utf16, Some(Some(refused))), None);
        let equals = "let 😀 ".len();
        assert_eq!(rename_target(&rope, equals, PositionEncoding::Utf16, None), None);
        let empty = lsp::PrepareRenameResponse::Range(range((1, 4), (1, 4)));
        assert_eq!(rename_target(&rope, cursor, PositionEncoding::Utf16, Some(Some(empty))), None);
    }
}
