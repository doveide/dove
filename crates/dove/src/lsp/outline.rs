//! A file's symbols as a tree, for the sidebar's Outline: each with its
//! kind, the detail a server gives (a field's type), the lines it spans and
//! where its name is. Servers answer `textDocument/documentSymbol` either as
//! a tree or as a flat list; a flat list is nested here by which symbol's
//! lines hold which.

use dove_lsp::{PositionEncoding, lsp_types as lsp};
use gpui_kit::component::input::Rope;

use super::editor_range;

/// One symbol of the outline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineSymbol {
    pub name: String,
    pub kind: lsp::SymbolKind,
    /// What the server says about it on one line ("Duration", "fn(&self)").
    pub detail: Option<String>,
    /// 0-based first and last line it spans.
    pub lines: (u32, u32),
    /// 0-based line and character column where its name is.
    pub name_at: (u32, u32),
    pub children: Vec<OutlineSymbol>,
}

/// The outline of a file from a server's answer, positions turned into
/// characters of `rope` (the text the server answered about).
pub(super) fn of_response(
    response: Option<lsp::DocumentSymbolResponse>,
    rope: &Rope,
    encoding: PositionEncoding,
) -> Vec<OutlineSymbol> {
    let convert = |range: lsp::Range| editor_range(rope, range, encoding);
    match response {
        None => Vec::new(),
        Some(lsp::DocumentSymbolResponse::Nested(tree)) => tree.into_iter().map(|node| nested(node, &convert)).collect(),
        Some(lsp::DocumentSymbolResponse::Flat(flat)) => nest(
            flat.into_iter()
                .map(|symbol| {
                    let range = convert(symbol.location.range);
                    OutlineSymbol {
                        name: symbol.name,
                        kind: symbol.kind,
                        detail: None,
                        lines: (range.start.line, range.end.line),
                        name_at: (range.start.line, range.start.character),
                        children: Vec::new(),
                    }
                })
                .collect(),
        ),
    }
}

fn nested(node: lsp::DocumentSymbol, convert: &impl Fn(lsp::Range) -> lsp::Range) -> OutlineSymbol {
    let range = convert(node.range);
    let name = convert(node.selection_range);
    OutlineSymbol {
        name: node.name,
        kind: node.kind,
        detail: node.detail.map(|detail| detail.lines().next().unwrap_or_default().trim().to_string()).filter(|d| !d.is_empty()),
        lines: (range.start.line, range.end.line),
        name_at: (name.start.line, name.start.character),
        children: node.children.unwrap_or_default().into_iter().map(|child| nested(child, convert)).collect(),
    }
}

/// A flat list nested: each symbol goes under the innermost one before it
/// whose lines hold its own.
pub fn nest(mut flat: Vec<OutlineSymbol>) -> Vec<OutlineSymbol> {
    // Outer symbols first where two start together.
    flat.sort_by(|a, b| a.lines.0.cmp(&b.lines.0).then(b.lines.1.cmp(&a.lines.1)));
    let mut roots: Vec<OutlineSymbol> = Vec::new();
    // The chain of open symbols, outermost first, as paths of indices.
    let mut open: Vec<usize> = Vec::new();
    for symbol in flat {
        // Close the open symbols that don't hold this one.
        while let Some(depth) = open.len().checked_sub(1) {
            let holder = at_path(&roots, &open[..=depth]);
            if holder.lines.0 <= symbol.lines.0 && symbol.lines.1 <= holder.lines.1 {
                break;
            }
            open.pop();
        }
        let siblings = if open.is_empty() { &mut roots } else { &mut at_path_mut(&mut roots, &open).children };
        siblings.push(symbol);
        open.push(siblings.len() - 1);
    }
    roots
}

fn at_path<'a>(roots: &'a [OutlineSymbol], path: &[usize]) -> &'a OutlineSymbol {
    let mut node = &roots[path[0]];
    for &ix in &path[1..] {
        node = &node.children[ix];
    }
    node
}

fn at_path_mut<'a>(roots: &'a mut [OutlineSymbol], path: &[usize]) -> &'a mut OutlineSymbol {
    let mut node = &mut roots[path[0]];
    for &ix in &path[1..] {
        node = &mut node.children[ix];
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbol(name: &str, lines: (u32, u32)) -> OutlineSymbol {
        OutlineSymbol {
            name: name.into(),
            kind: lsp::SymbolKind::FUNCTION,
            detail: None,
            lines,
            name_at: (lines.0, 0),
            children: Vec::new(),
        }
    }

    fn names(tree: &[OutlineSymbol]) -> Vec<String> {
        tree.iter()
            .map(|node| {
                if node.children.is_empty() {
                    node.name.clone()
                } else {
                    format!("{}[{}]", node.name, names(&node.children).join(","))
                }
            })
            .collect()
    }

    #[test]
    fn a_flat_list_nests_by_the_lines_each_symbol_holds() {
        let flat = vec![
            symbol("b", (12, 14)),
            symbol("Impl", (10, 20)),
            symbol("c", (16, 19)),
            symbol("inner", (17, 18)),
            symbol("free", (22, 30)),
            symbol("a", (0, 3)),
        ];
        assert_eq!(names(&nest(flat)), vec!["a", "Impl[b,c[inner]]", "free"]);
    }

    #[test]
    fn a_symbol_starting_with_its_holder_goes_inside_it() {
        let flat = vec![symbol("field", (5, 5)), symbol("Struct", (5, 9))];
        assert_eq!(names(&nest(flat)), vec!["Struct[field]"]);
    }
}
