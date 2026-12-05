//! The symbols a server lists for a file (`textDocument/documentSymbol`)
//! and for the project (`workspace/symbol`), as the flight sheet shows
//! them: one flat list, each symbol with what it is in and where it is.

use std::path::{Path, PathBuf};

use dove_lsp::{PositionEncoding, lsp_types as lsp, uri_to_path};
use gpui_kit::component::input::Rope;

use super::{char_column, editor_range};

/// What joins a symbol's containers: "Queue › Inner".
const INSIDE: &str = " › ";

/// One symbol of a file or of the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: lsp::SymbolKind,
    /// What it is in, outermost first ("Queue › Inner"); `None` at the top.
    pub container: Option<String>,
    pub path: PathBuf,
    /// Where its name starts, the column counted in `encoding`.
    position: lsp::Position,
    encoding: PositionEncoding,
}

impl Symbol {
    /// Its 1-based line.
    pub fn line(&self) -> u32 {
        self.position.line + 1
    }

    /// Its 1-based line and column in characters. A project symbol's file
    /// is read for it when the server counts columns another way.
    pub fn place(&self) -> (u32, u32) {
        let column = match self.encoding {
            PositionEncoding::Utf32 => self.position.character,
            _ if self.position.character == 0 => 0,
            encoding => {
                let text = std::fs::read_to_string(&self.path).unwrap_or_default();
                let line = text.split('\n').nth(self.position.line as usize).unwrap_or_default();
                char_column(line.strip_suffix('\r').unwrap_or(line), self.position.character, encoding)
            }
        };
        (self.position.line + 1, column + 1)
    }

    /// "function", "struct": the kind in a word.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            lsp::SymbolKind::FILE => "file",
            lsp::SymbolKind::MODULE => "module",
            lsp::SymbolKind::NAMESPACE => "namespace",
            lsp::SymbolKind::PACKAGE => "package",
            lsp::SymbolKind::CLASS => "class",
            lsp::SymbolKind::METHOD => "method",
            lsp::SymbolKind::PROPERTY => "property",
            lsp::SymbolKind::FIELD => "field",
            lsp::SymbolKind::CONSTRUCTOR => "constructor",
            lsp::SymbolKind::ENUM => "enum",
            lsp::SymbolKind::INTERFACE => "interface",
            lsp::SymbolKind::FUNCTION => "function",
            lsp::SymbolKind::VARIABLE => "variable",
            lsp::SymbolKind::CONSTANT => "constant",
            lsp::SymbolKind::STRING => "string",
            lsp::SymbolKind::NUMBER => "number",
            lsp::SymbolKind::BOOLEAN => "boolean",
            lsp::SymbolKind::ARRAY => "array",
            lsp::SymbolKind::OBJECT => "object",
            lsp::SymbolKind::KEY => "key",
            lsp::SymbolKind::NULL => "null",
            lsp::SymbolKind::ENUM_MEMBER => "enum member",
            lsp::SymbolKind::STRUCT => "struct",
            lsp::SymbolKind::EVENT => "event",
            lsp::SymbolKind::OPERATOR => "operator",
            lsp::SymbolKind::TYPE_PARAMETER => "type parameter",
            _ => "symbol",
        }
    }
}

/// A file's symbols in the server's order, a tree's children after their
/// parent. Positions are turned into characters of `rope`, the text the
/// server answered about.
pub(super) fn of_document(
    response: Option<lsp::DocumentSymbolResponse>,
    path: &Path,
    rope: &Rope,
    encoding: PositionEncoding,
) -> Vec<Symbol> {
    let symbol = |name: String, kind, container: Option<String>, start: lsp::Position| Symbol {
        name,
        kind,
        container: container.filter(|container| !container.is_empty()),
        path: path.to_path_buf(),
        position: editor_range(rope, lsp::Range::new(start, start), encoding).start,
        encoding: PositionEncoding::Utf32,
    };
    match response {
        None => Vec::new(),
        Some(lsp::DocumentSymbolResponse::Flat(symbols)) => symbols
            .into_iter()
            .map(|flat| symbol(flat.name, flat.kind, flat.container_name, flat.location.range.start))
            .collect(),
        Some(lsp::DocumentSymbolResponse::Nested(tree)) => {
            let mut symbols = Vec::new();
            // Depth first, without recursion: a server's tree is as deep as
            // the code it describes.
            let mut pending: Vec<(lsp::DocumentSymbol, Option<String>)> =
                tree.into_iter().rev().map(|root| (root, None)).collect();
            while let Some((node, container)) = pending.pop() {
                let inside = match &container {
                    Some(container) => format!("{container}{INSIDE}{}", node.name),
                    None => node.name.clone(),
                };
                pending.extend(node.children.into_iter().flatten().rev().map(|child| (child, Some(inside.clone()))));
                symbols.push(symbol(node.name, node.kind, container, node.selection_range.start));
            }
            symbols
        }
    }
}

/// The project's symbols a server found, in its order. Those outside files
/// (a library's virtual documents) are left out.
pub(super) fn of_workspace(response: Option<lsp::WorkspaceSymbolResponse>, encoding: PositionEncoding) -> Vec<Symbol> {
    let symbol = |name: String, kind, container: Option<String>, uri: &lsp::Uri, position: lsp::Position| {
        Some(Symbol {
            name,
            kind,
            container: container.filter(|container| !container.is_empty()),
            path: uri_to_path(uri)?,
            position,
            encoding,
        })
    };
    match response {
        None => Vec::new(),
        Some(lsp::WorkspaceSymbolResponse::Flat(symbols)) => symbols
            .into_iter()
            .filter_map(|flat| {
                symbol(flat.name, flat.kind, flat.container_name, &flat.location.uri, flat.location.range.start)
            })
            .collect(),
        Some(lsp::WorkspaceSymbolResponse::Nested(symbols)) => symbols
            .into_iter()
            .filter_map(|found| match &found.location {
                lsp::OneOf::Left(location) => {
                    symbol(found.name, found.kind, found.container_name, &location.uri, location.range.start)
                }
                // Only the file is known: its top.
                lsp::OneOf::Right(place) => {
                    symbol(found.name, found.kind, found.container_name, &place.uri, lsp::Position::default())
                }
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_lsp::path_to_uri;
    use serde_json::json;

    fn span(line: u32, from: u32, to: u32) -> serde_json::Value {
        json!({ "start": { "line": line, "character": from }, "end": { "line": line, "character": to } })
    }

    fn names(symbols: &[Symbol]) -> Vec<(&str, Option<&str>, (u32, u32))> {
        symbols.iter().map(|symbol| (symbol.name.as_str(), symbol.container.as_deref(), symbol.place())).collect()
    }

    #[test]
    fn a_tree_flattens_parents_first_with_their_containers() {
        let rope = Rope::from("mod queue {\n    struct Queue;\n    impl Queue {\n        fn push() {}\n        fn pop() {}\n    }\n}\nfn main() {}\n");
        let response = serde_json::from_value(json!([
            {
                "name": "queue", "kind": 2, "range": span(0, 0, 11), "selectionRange": span(0, 4, 9),
                "children": [
                    { "name": "Queue", "kind": 23, "range": span(1, 4, 17), "selectionRange": span(1, 11, 16) },
                    {
                        "name": "impl Queue", "kind": 19, "range": span(2, 4, 16), "selectionRange": span(2, 9, 14),
                        "children": [
                            { "name": "push", "kind": 6, "range": span(3, 8, 20), "selectionRange": span(3, 11, 15) },
                            { "name": "pop", "kind": 6, "range": span(4, 8, 19), "selectionRange": span(4, 11, 14), "children": [] },
                        ],
                    },
                ],
            },
            { "name": "main", "kind": 12, "range": span(7, 0, 12), "selectionRange": span(7, 3, 7) },
        ]))
        .unwrap();
        let symbols = of_document(Some(response), Path::new("/p/src/lib.rs"), &rope, PositionEncoding::Utf16);
        assert_eq!(
            names(&symbols),
            [
                ("queue", None, (1, 5)),
                ("Queue", Some("queue"), (2, 12)),
                ("impl Queue", Some("queue"), (3, 10)),
                ("push", Some("queue › impl Queue"), (4, 12)),
                ("pop", Some("queue › impl Queue"), (5, 12)),
                ("main", None, (8, 4)),
            ]
        );
        assert_eq!(symbols[1].kind, lsp::SymbolKind::STRUCT);
        assert_eq!(symbols[1].kind_label(), "struct");
        assert_eq!(symbols[3].line(), 4);
        assert!(symbols.iter().all(|symbol| symbol.path == Path::new("/p/src/lib.rs")));
    }

    #[test]
    fn a_flat_list_keeps_its_container_names() {
        let rope = Rope::from("struct Queue;\nfn push() {}\n");
        let uri = path_to_uri(Path::new("/p/src/lib.rs"));
        let response = serde_json::from_value(json!([
            { "name": "Queue", "kind": 23, "location": { "uri": uri, "range": span(0, 7, 12) } },
            { "name": "push", "kind": 12, "containerName": "Queue", "location": { "uri": uri, "range": span(1, 3, 7) } },
            { "name": "top", "kind": 13, "containerName": "", "location": { "uri": uri, "range": span(1, 0, 0) } },
        ]))
        .unwrap();
        let symbols = of_document(Some(response), Path::new("/p/src/lib.rs"), &rope, PositionEncoding::Utf8);
        assert_eq!(
            names(&symbols),
            [("Queue", None, (1, 8)), ("push", Some("Queue"), (2, 4)), ("top", None, (2, 1))]
        );
    }

    #[test]
    fn columns_become_characters_of_the_text() {
        // "größe" before the name: 'ö' and 'ß' are two bytes each, '😀' two
        // UTF-16 units.
        let rope = Rope::from("let größe = 1; let 😀x = 2; fn after() {}\n");
        let character = "let größe = 1; let 😀x = 2; fn ".chars().count() as u32;
        let utf16 = "let größe = 1; let 😀x = 2; fn ".encode_utf16().count() as u32;
        let utf8 = "let größe = 1; let 😀x = 2; fn ".len() as u32;
        for (encoding, column) in [(PositionEncoding::Utf16, utf16), (PositionEncoding::Utf8, utf8), (PositionEncoding::Utf32, character)] {
            let response = serde_json::from_value(json!([
                { "name": "after", "kind": 12, "range": span(0, 0, column + 5), "selectionRange": span(0, column, column + 5) },
            ]))
            .unwrap();
            let symbols = of_document(Some(response), Path::new("/p/a.rs"), &rope, encoding);
            assert_eq!(symbols[0].place(), (1, character + 1), "{encoding:?}");
        }
    }

    #[test]
    fn empty_answers_are_no_symbols() {
        let rope = Rope::from("");
        assert!(of_document(None, Path::new("/p/a.rs"), &rope, PositionEncoding::Utf16).is_empty());
        let nested = lsp::DocumentSymbolResponse::Nested(Vec::new());
        assert!(of_document(Some(nested), Path::new("/p/a.rs"), &rope, PositionEncoding::Utf16).is_empty());
        let flat = lsp::DocumentSymbolResponse::Flat(Vec::new());
        assert!(of_document(Some(flat), Path::new("/p/a.rs"), &rope, PositionEncoding::Utf16).is_empty());
        assert!(of_workspace(None, PositionEncoding::Utf16).is_empty());
        assert!(of_workspace(Some(lsp::WorkspaceSymbolResponse::Flat(Vec::new())), PositionEncoding::Utf16).is_empty());
    }

    #[test]
    fn project_symbols_keep_files_and_read_columns_from_them() {
        let dir = std::env::temp_dir().join(format!("dove-symbols-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shape.rs");
        std::fs::write(&path, "// 😀\r\n/* é */ struct Shape;\r\n").unwrap();
        let uri = path_to_uri(&path);
        // UTF-8 columns: "/* é */ struct " is 16 bytes, 15 characters.
        let response = serde_json::from_value(json!([
            { "name": "Shape", "kind": 23, "containerName": "shape", "location": { "uri": uri, "range": span(1, 16, 21) } },
            { "name": "docs", "kind": 2, "location": { "uri": "https://doc.rust-lang.org/std", "range": span(0, 0, 0) } },
        ]))
        .unwrap();
        let symbols = of_workspace(Some(response), PositionEncoding::Utf8);
        assert_eq!(symbols.len(), 1, "a symbol outside files is left out");
        assert_eq!(symbols[0].path, path);
        assert_eq!(symbols[0].container.as_deref(), Some("shape"));
        assert_eq!(symbols[0].place(), (2, 16));

        // LSP 3.17's form, one with only its file.
        let response = serde_json::from_value(json!([
            { "name": "Shape", "kind": 23, "location": { "uri": uri, "range": span(1, 16, 21) } },
            { "name": "shape", "kind": 2, "location": { "uri": uri } },
        ]))
        .unwrap();
        let symbols = of_workspace(Some(response), PositionEncoding::Utf8);
        assert_eq!(names(&symbols), [("Shape", None, (2, 16)), ("shape", None, (1, 1))]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
