//! Finding a block by name: a function, method, class, struct, enum,
//! trait, impl or module. dove's tree-sitter grammars find definitions in
//! the languages it parses; elsewhere a line that defines the name (`fn`,
//! `def`, `class`, … or `name(` opening a brace) starts the block and its
//! brackets, else its indentation, end it.
//!
//! A block has a core (the definition with its attributes or decorators)
//! and docs (the comments right above it): `replace` swaps the core and
//! keeps the docs, `delete` removes both, `insert_before` goes above both.

use std::path::Path;

use regex::Regex;

use crate::{guards::ast::Lang, tools::view};

/// One definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// `fn parse`, `class Parser`.
    pub what: String,
    /// Containers, outermost first (`Parser` for its methods).
    pub path: Vec<String>,
    pub name: String,
    /// 1-based lines: the docs' first line (= `first` without docs), the
    /// core's first and last.
    pub docs: u32,
    pub first: u32,
    pub last: u32,
}

impl Block {
    /// `Parser::parse (fn, line 80)` for messages.
    pub fn describe(&self) -> String {
        let mut name = self.path.clone();
        name.push(self.name.clone());
        format!("`{}` ({}, line {})", name.join("::"), self.what, self.first)
    }
}

pub enum Lookup {
    One(Block),
    /// No block of that name; the names there are.
    None(Vec<String>),
    Many(Vec<Block>),
}

/// The block `symbol` names in `text` (lines `lines`). `symbol` may be
/// qualified (`Parser::parse`, `Parser.parse`); `line` picks among
/// same-named blocks the one starting or lying on that line.
pub fn find(path: &Path, text: &str, lines: &[&str], symbol: &str, line: Option<u32>) -> Lookup {
    let all = match Lang::of(path).and_then(|lang| syntax_blocks(lang, text)) {
        Some(blocks) => blocks,
        None => keyword_blocks(lines),
    };
    let parts: Vec<&str> = symbol.split(['.', ':']).map(str::trim).filter(|part| !part.is_empty()).collect();
    let Some((name, qualifiers)) = parts.split_last() else { return Lookup::None(Vec::new()) };
    let mut found: Vec<Block> = all
        .iter()
        .filter(|block| {
            block.name == *name && block.path.len() >= qualifiers.len() && block.path[block.path.len() - qualifiers.len()..] == *qualifiers
        })
        .cloned()
        .collect();
    if found.len() > 1
        && let Some(line) = line
    {
        let exact: Vec<Block> = found.iter().filter(|block| block.first == line || block.docs == line).cloned().collect();
        found =
            if exact.is_empty() { found.into_iter().filter(|block| (block.docs..=block.last).contains(&line)).collect() } else { exact };
        // The innermost of nested blocks that hold the line.
        found.sort_by_key(|block| block.last - block.first);
        found.truncate(1);
    }
    match found.len() {
        0 => {
            let mut names: Vec<String> = all
                .iter()
                .map(|block| {
                    let mut path = block.path.clone();
                    path.push(block.name.clone());
                    path.join("::")
                })
                .collect();
            names.dedup();
            Lookup::None(names)
        }
        1 => Lookup::One(found.remove(0)),
        _ => Lookup::Many(found),
    }
}

/// Node kinds that define something, by language, and the word messages
/// use for them.
fn definition(lang: Lang, kind: &str) -> Option<&'static str> {
    use Lang::*;
    Some(match (lang, kind) {
        (Rust, "function_item" | "function_signature_item") => "fn",
        (Rust, "struct_item") => "struct",
        (Rust, "enum_item") => "enum",
        (Rust, "union_item") => "union",
        (Rust, "trait_item") => "trait",
        (Rust, "impl_item") => "impl",
        (Rust, "mod_item") => "mod",
        (Rust, "macro_definition") => "macro",
        (Rust, "const_item") => "const",
        (Rust, "static_item") => "static",
        (Rust, "type_item") => "type",
        (Python, "function_definition") => "def",
        (Python, "class_definition") => "class",
        (TypeScript | Tsx | JavaScript, "function_declaration" | "generator_function_declaration") => "function",
        (TypeScript | Tsx | JavaScript, "class_declaration" | "abstract_class_declaration") => "class",
        (TypeScript | Tsx | JavaScript, "method_definition") => "method",
        (TypeScript | Tsx, "interface_declaration") => "interface",
        (TypeScript | Tsx, "type_alias_declaration") => "type",
        (TypeScript | Tsx, "enum_declaration") => "enum",
        (TypeScript | Tsx, "internal_module" | "module") => "namespace",
        (TypeScript | Tsx | JavaScript, "variable_declarator") => "const",
        (Go, "function_declaration") => "func",
        (Go, "method_declaration") => "method",
        (Go, "type_spec") => "type",
        (C | Cpp, "function_definition") => "function",
        (C | Cpp, "struct_specifier") => "struct",
        (C | Cpp, "union_specifier") => "union",
        (C | Cpp, "enum_specifier") => "enum",
        (Cpp, "class_specifier") => "class",
        (Cpp, "namespace_definition") => "namespace",
        (Bash, "function_definition") => "function",
        _ => return None,
    })
}

fn node_text<'t>(node: tree_sitter::Node<'_>, text: &'t str) -> &'t str {
    &text[node.byte_range()]
}

/// A definition's name; C-style declarators are followed down to theirs.
fn name_of(lang: Lang, node: tree_sitter::Node<'_>, text: &str) -> Option<String> {
    match node.kind() {
        "impl_item" => {
            let ty = node_text(node.child_by_field_name("type")?, text);
            return Some(ty.split('<').next().unwrap_or(ty).trim().to_owned());
        }
        "variable_declarator" => {
            let value = node.child_by_field_name("value")?;
            if !matches!(value.kind(), "arrow_function" | "function_expression" | "function" | "class") {
                return None;
            }
        }
        "function_definition" if matches!(lang, Lang::C | Lang::Cpp) => {
            let mut declarator = node.child_by_field_name("declarator")?;
            while let Some(inner) = declarator.child_by_field_name("declarator") {
                declarator = inner;
            }
            return Some(node_text(declarator, text).to_owned());
        }
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
            node.child_by_field_name("body")?;
        }
        _ => {}
    }
    Some(node_text(node.child_by_field_name("name")?, text).to_owned())
}

/// The node whose lines a definition takes: wrappers that belong to it
/// (`export`, Python decorators, a `const` statement, Go's `type` keyword).
fn extent(node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    let mut node = node;
    if node.kind() == "variable_declarator"
        && let Some(parent) = node.parent()
        && matches!(parent.kind(), "lexical_declaration" | "variable_declaration")
    {
        node = parent;
    }
    if node.kind() == "type_spec"
        && let Some(parent) = node.parent()
        && parent.kind() == "type_declaration"
        && parent.named_child_count() == 1
    {
        node = parent;
    }
    while let Some(parent) = node.parent() {
        if matches!(parent.kind(), "export_statement" | "decorated_definition") {
            node = parent;
        } else {
            break;
        }
    }
    node
}

fn last_row(node: tree_sitter::Node<'_>) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row { end.row - 1 } else { end.row }
}

fn syntax_blocks(lang: Lang, text: &str) -> Option<Vec<Block>> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&lang.ts()).ok()?;
    let tree = parser.parse(text, None)?;
    let mut out = Vec::new();
    walk(lang, tree.root_node(), text, &mut Vec::new(), &mut out);
    Some(out)
}

fn walk(lang: Lang, node: tree_sitter::Node<'_>, text: &str, path: &mut Vec<String>, out: &mut Vec<Block>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let named = definition(lang, child.kind()).and_then(|what| Some((what, name_of(lang, child, text)?)));
        let Some((what, name)) = named else {
            walk(lang, child, text, path, out);
            continue;
        };
        // C++ `Parser::parse` defined outside its class.
        let (qualifiers, name) = match name.rsplit_once("::") {
            Some((outer, inner)) => (outer.split("::").map(str::to_owned).collect::<Vec<_>>(), inner.to_owned()),
            None => (Vec::new(), name),
        };
        let core = extent(child);
        let mut first = core.start_position().row;
        let mut docs = first;
        // Walk up over what touches the definition: attributes and
        // decorators join the core, comments above them are its docs. A
        // blank line ends the walk.
        let mut edge = first;
        let mut in_docs = false;
        let mut above = core.prev_named_sibling();
        while let Some(sibling) = above {
            if last_row(sibling) + 1 < edge {
                break;
            }
            let kind = sibling.kind();
            if !in_docs && (kind.contains("attribute") || kind == "decorator") {
                first = sibling.start_position().row;
            } else if kind.contains("comment") {
                in_docs = true;
            } else {
                break;
            }
            edge = sibling.start_position().row;
            docs = edge;
            above = sibling.prev_named_sibling();
        }
        let mut full_path = path.clone();
        full_path.extend(qualifiers);
        out.push(Block {
            what: what.to_owned(),
            path: full_path,
            name: name.clone(),
            docs: docs as u32 + 1,
            first: first as u32 + 1,
            last: last_row(core) as u32 + 1,
        });
        path.push(name);
        walk(lang, child, text, path, out);
        path.pop();
    }
}

/// Without a grammar: lines that define a name.
fn keyword_blocks(lines: &[&str]) -> Vec<Block> {
    let keyword = Regex::new(
        r"^\s*(?:(?:pub(?:\([^)]*\))?|export|default|async|static|public|private|protected|internal|abstract|final|sealed|override|virtual|inline|open|data|case)\s+)*(fn|def|function|class|struct|enum|trait|interface|impl|func|fun|sub|module|object|record|namespace|proc)\s+([A-Za-z_$][\w$]*)",
    )
    .expect("a valid pattern");
    let call = Regex::new(r"^\s*(?:[\w<>\[\],*&:]+\s+)+([A-Za-z_$][\w$]*)\s*\([^;]*$").expect("a valid pattern");
    let control = ["if", "for", "while", "switch", "return", "catch", "else", "do", "new", "throw"];
    let mut out = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index as u32 + 1;
        let (what, name) = if let Some(found) = keyword.captures(line) {
            (found[1].to_owned(), found[2].to_owned())
        } else if let Some(found) = call.captures(line)
            && !control.contains(&&found[1])
            && opens_brace(lines, index)
        {
            ("function".to_owned(), found[1].to_owned())
        } else {
            continue;
        };
        let last = bracket_end(lines, number).or_else(|| indent_end(lines, index)).unwrap_or(number);
        out.push(Block { what, path: Vec::new(), name, docs: number, first: number, last });
    }
    out
}

fn opens_brace(lines: &[&str], index: usize) -> bool {
    lines[index].trim_end().ends_with('{') || lines.get(index + 1).is_some_and(|next| next.trim() == "{")
}

/// The outermost bracket pair opened on `line` (or on the next line when it
/// holds only the opening bracket).
fn bracket_end(lines: &[&str], line: u32) -> Option<u32> {
    let pairs = view::bracket_pairs(lines);
    let from = |open: u32| pairs.iter().filter(|(start, _)| *start == open).map(|(_, end)| *end).max();
    from(line).or_else(|| {
        let next = lines.get(line as usize)?;
        matches!(next.trim(), "{" | "[" | "(").then(|| from(line + 1)).flatten()
    })
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The lines below `index` indented deeper than it.
fn indent_end(lines: &[&str], index: usize) -> Option<u32> {
    let base = indent_of(lines[index]);
    let mut last = None;
    for (i, text) in lines.iter().enumerate().skip(index + 1) {
        if text.trim().is_empty() {
            continue;
        }
        if indent_of(text) <= base {
            break;
        }
        last = Some(i as u32 + 1);
    }
    last
}
