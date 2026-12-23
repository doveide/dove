use std::{
    cell::RefCell,
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::{HighlightStyle, SharedString, Task};
use gpui_base::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit as BaseInputEdit, InputHighlighter,
    InputHighlighterFactory, RopeExt as _, SyntaxObjectKind,
};
use ropey::Rope;
use sum_tree::Bias;
use tree_sitter::{InputEdit, ParseOptions, Point};

use super::{LanguageRegistry, SyntaxHighlighter, highlighter::parse_input_bytes};

pub(crate) fn input_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        LanguageRegistry::singleton().has_parser(language).then(|| {
            Box::new(TreeSitterInputHighlighter::new(language)) as Box<dyn InputHighlighter>
        })
    })
}

const SYNC_PARSE_TIMEOUT: Duration = Duration::from_millis(2);
const SYNC_PARSE_MAX_BYTES: usize = 256 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);

struct TreeSitterInputHighlighter {
    inner: Rc<RefCell<SyntaxHighlighter>>,
    parse_task: Rc<RefCell<Option<Task<()>>>>,
    /// dove patch (breadcrumb symbols): the last answer of `symbol_at`, by
    /// offset, tree and text length, so a view asking every frame walks the
    /// tree only when one of them changed.
    symbol: RefCell<Option<((usize, usize, usize), Option<SharedString>)>>,
}

impl TreeSitterInputHighlighter {
    fn new(language: &str) -> Self {
        Self {
            inner: Rc::new(RefCell::new(SyntaxHighlighter::new(language))),
            parse_task: Rc::new(RefCell::new(None)),
            symbol: RefCell::new(None),
        }
    }

    /// Settle after the edits reached the tree: drop a pending background
    /// parse when the synchronous one `completed`, or schedule one for `text`.
    fn finish_update(
        &mut self,
        completed: bool,
        text: &Rope,
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        if completed {
            self.parse_task.borrow_mut().take();
            return;
        }

        let highlighter = self.inner.clone();
        let parse_task = self.parse_task.clone();
        let language = highlighter.borrow().language().clone();
        let old_tree = highlighter.borrow().tree().cloned();
        let injection_data = highlighter.borrow().injection_parse_data();
        let text = text.clone();
        let text_for_apply = text.clone();
        let cancel = Arc::new(AtomicBool::new(false));

        let task = cx.spawn_in(window, async move |entity, cx| {
            struct CancelOnDrop(Arc<AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _cancel_guard = CancelOnDrop(cancel.clone());
            cx.background_executor().timer(PARSE_DEBOUNCE).await;

            let parse_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (mut parser, grammar) =
                        LanguageRegistry::singleton().parser(&language).ok()?;
                    parser.set_language(&grammar).ok()?;
                    let mut progress = |_: &tree_sitter::ParseState| {
                        if parse_cancel.load(Ordering::Relaxed) {
                            std::ops::ControlFlow::Break(())
                        } else {
                            std::ops::ControlFlow::Continue(())
                        }
                    };
                    let options = ParseOptions::new().progress_callback(&mut progress);
                    let tree = parser.parse_with_options(
                        &mut |offset, _| parse_input_bytes(&text, offset),
                        old_tree.as_ref(),
                        Some(options),
                    )?;
                    if parse_cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    // dove patch (bounded injections): timed, so the next
                    // edit knows whether this pass fits the UI thread's budget.
                    let started = std::time::Instant::now();
                    let injections = injection_data.map_or_else(Default::default, |data| {
                        SyntaxHighlighter::compute_injection_layers(data, &tree, &text)
                    });
                    let injection_cost = started.elapsed();
                    let folds = if folding {
                        extract_fold_ranges(&tree)
                    } else {
                        Vec::new()
                    };
                    Some((tree, injections, folds, injection_cost))
                })
                .await;

            if let Some((tree, injections, folds, injection_cost)) = result {
                highlighter.borrow_mut().apply_background_tree(
                    tree,
                    &text_for_apply,
                    injections,
                    injection_cost,
                );
                let _ = entity.update(cx, |state, cx| {
                    state.apply_highlighter_fold_candidates(folds, cx);
                });
            }
        });
        parse_task.borrow_mut().replace(task);
    }
}

impl SyntaxHighlighter {
    pub(crate) fn update_input(
        &mut self,
        edit: Option<BaseInputEdit>,
        text: &Rope,
        timeout: Option<Duration>,
    ) -> bool {
        self.update(edit.map(to_tree_sitter_edit), text, timeout)
    }
}

impl InputHighlighter for TreeSitterInputHighlighter {
    fn language(&self) -> SharedString {
        self.inner.borrow().language().clone()
    }

    fn update(
        &mut self,
        edit: Option<BaseInputEdit>,
        text: &Rope,
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        let edit = edit.map(to_tree_sitter_edit);
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if text.len() > SYNC_PARSE_MAX_BYTES {
                highlighter.edit_tree(edit, text);
                false
            } else {
                highlighter.update(edit, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn update_batch(
        &mut self,
        edits: &[(BaseInputEdit, Rope)],
        folding: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<EditorState>,
    ) {
        let Some((_, text)) = edits.last() else {
            return;
        };
        let edits: Vec<InputEdit> = edits
            .iter()
            .map(|(edit, _)| to_tree_sitter_edit(*edit))
            .collect();
        let completed = {
            let mut highlighter = self.inner.borrow_mut();
            if text.len() > SYNC_PARSE_MAX_BYTES {
                for edit in edits {
                    highlighter.edit_tree(Some(edit), text);
                }
                false
            } else {
                highlighter.update_edits(&edits, text, Some(SYNC_PARSE_TIMEOUT))
            }
        };
        self.finish_update(completed, text, folding, window, cx);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        self.inner.borrow().styles(range, resolver)
    }
    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.inner
            .borrow()
            .tree()
            .map(extract_fold_ranges)
            .unwrap_or_default()
    }

    fn fold_ranges_for_edit(&self, range: Range<usize>, _: &Rope) -> Vec<FoldRange> {
        self.inner
            .borrow()
            .tree()
            .map(|tree| extract_fold_ranges_in_range(tree, range))
            .unwrap_or_default()
    }

    // dove patch (breadcrumb symbols)
    fn symbol_at(&self, text: &Rope, offset: usize) -> Option<SharedString> {
        let highlighter = self.inner.borrow();
        let tree = highlighter.tree()?;
        let key = (offset, tree.root_node().id(), text.len());
        let cached = self
            .symbol
            .borrow()
            .as_ref()
            .filter(|(cached, _)| *cached == key)
            .map(|(_, symbol)| symbol.clone());
        if let Some(symbol) = cached {
            return symbol;
        }
        let symbol = enclosing_symbol(tree, text, offset, highlighter.language());
        *self.symbol.borrow_mut() = Some((key, symbol.clone()));
        symbol
    }

    // dove patch (minimap)
    fn revision(&self) -> Option<u64> {
        Some(self.inner.borrow().revision())
    }

    // dove patch (vim hooks): parser-agnostic syntax text objects (`af`/`if`, `ac`/`ic`, `aa`/`ia`, `as`/`is`).
    fn syntax_node_range(
        &self,
        text: &Rope,
        offset: usize,
        kind: SyntaxObjectKind,
        inner: bool,
    ) -> Option<Range<usize>> {
        let highlighter = self.inner.borrow();
        let tree = highlighter.tree()?;
        find_syntax_object(tree, text, offset, kind, inner)
    }
}

fn to_tree_sitter_edit(edit: BaseInputEdit) -> InputEdit {
    InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: Point::new(edit.start_position.row, edit.start_position.column),
        old_end_position: Point::new(edit.old_end_position.row, edit.old_end_position.column),
        new_end_position: Point::new(edit.new_end_position.row, edit.new_end_position.column),
    }
}

/// dove patch (breadcrumb symbols): what a definition node is to the
/// breadcrumb.
#[derive(Clone, Copy, PartialEq)]
enum SymbolKind {
    Function,
    Type,
    Namespace,
}

/// The definitions of C, C++, Rust, Go, TypeScript, JavaScript and Python
/// that the breadcrumb names.
fn symbol_kind(node: tree_sitter::Node) -> Option<SymbolKind> {
    Some(match node.kind() {
        "function_definition"
        | "function_declaration"
        | "generator_function_declaration"
        | "function_item"
        | "method_declaration"
        | "method_definition" => SymbolKind::Function,
        // `const f = () => {}` names its function.
        "variable_declarator"
            if node.child_by_field_name("value").is_some_and(|value| {
                matches!(
                    value.kind(),
                    "arrow_function" | "function_expression" | "function" | "generator_function"
                )
            }) =>
        {
            SymbolKind::Function
        }
        // A C or C++ type with a body; without one it is only a use.
        "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
            if node.child_by_field_name("body").is_some() =>
        {
            SymbolKind::Type
        }
        "class_definition"
        | "class_declaration"
        | "abstract_class_declaration"
        | "interface_declaration"
        | "enum_declaration"
        | "struct_item"
        | "enum_item"
        | "union_item"
        | "trait_item"
        | "impl_item"
        | "type_spec" => SymbolKind::Type,
        "namespace_definition" | "internal_module" | "module" => SymbolKind::Namespace,
        "mod_item" if node.child_by_field_name("body").is_some() => SymbolKind::Namespace,
        _ => return None,
    })
}

/// The text of `node`, without whitespace and generic arguments.
fn symbol_text(node: tree_sitter::Node, text: &Rope) -> Option<String> {
    let range = node.byte_range();
    let source = text.slice(range.start.min(text.len())..range.end.min(text.len())).to_string();
    let name: String = source
        .split(['<', '['])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let name = name.trim_start_matches(['*', '&']).to_owned();
    (!name.is_empty()).then_some(name)
}

/// The name a definition is known by: its `name`, a C or C++ function's
/// declarator (`Queue::submit` when defined out of line), an `impl`'s type
/// and a Go method's receiver type with the method.
fn symbol_name(node: tree_sitter::Node, text: &Rope, separator: &str) -> Option<String> {
    match node.kind() {
        "impl_item" => return symbol_text(node.child_by_field_name("type")?, text),
        "method_declaration" => {
            let name = symbol_text(node.child_by_field_name("name")?, text)?;
            let receiver = node
                .child_by_field_name("receiver")
                .and_then(|receiver| receiver.named_child(0))
                .and_then(|parameter| parameter.child_by_field_name("type"))
                .and_then(|ty| symbol_text(ty, text));
            return Some(match receiver {
                Some(receiver) => format!("{receiver}{separator}{name}"),
                None => name,
            });
        }
        _ => {}
    }
    if let Some(name) = node.child_by_field_name("name") {
        return symbol_text(name, text);
    }
    // A C or C++ function: down its declarators to the name.
    let mut declarator = node.child_by_field_name("declarator")?;
    loop {
        if let Some(inner) = declarator.child_by_field_name("declarator") {
            declarator = inner;
        } else if declarator.kind() == "reference_declarator"
            && let Some(inner) = declarator.named_child(0)
        {
            declarator = inner;
        } else {
            break;
        }
    }
    symbol_text(declarator, text)
}

/// The innermost function or type around `offset`, qualified by the types
/// around it, or the namespaces around it when there is neither.
fn enclosing_symbol(
    tree: &tree_sitter::Tree,
    text: &Rope,
    offset: usize,
    language: &str,
) -> Option<SharedString> {
    let separator = match language {
        "c" | "cpp" | "rust" => "::",
        _ => ".",
    };
    let mut node = tree.root_node().descendant_for_byte_range(offset, offset)?;
    let mut function = None;
    // Innermost first.
    let mut types = Vec::new();
    let mut namespaces = Vec::new();
    loop {
        match symbol_kind(node) {
            // A function inside another function or a type stands for both.
            Some(SymbolKind::Function) if function.is_none() && types.is_empty() => {
                function = symbol_name(node, text, separator);
            }
            Some(SymbolKind::Type) => types.extend(symbol_name(node, text, separator)),
            Some(SymbolKind::Namespace) => namespaces.extend(symbol_name(node, text, separator)),
            _ => {}
        }
        let Some(parent) = node.parent() else {
            break;
        };
        node = parent;
    }
    let parts: Vec<String> = if function.is_some() || !types.is_empty() {
        types.into_iter().rev().chain(function).collect()
    } else {
        namespaces.into_iter().rev().collect()
    };
    (!parts.is_empty()).then(|| parts.join(separator).into())
}

fn extract_fold_ranges(tree: &tree_sitter::Tree) -> Vec<FoldRange> {
    extract_fold_ranges_in_range(tree, 0..usize::MAX)
}

fn extract_fold_ranges_in_range(
    tree: &tree_sitter::Tree,
    byte_range: Range<usize>,
) -> Vec<FoldRange> {
    fn collect(node: tree_sitter::Node, bytes: &Range<usize>, ranges: &mut Vec<FoldRange>) {
        if node.end_byte() <= bytes.start || node.start_byte() >= bytes.end {
            return;
        }
        let start = node.start_position().row;
        let end = node.end_position().row;
        if end.saturating_sub(start) < 2 {
            return;
        }
        ranges.push(FoldRange::new(start, end));
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            collect(child, bytes, ranges);
        }
    }

    let root = tree.root_node();
    let mut ranges = Vec::new();
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        collect(child, &byte_range, &mut ranges);
    }
    ranges.sort_by_key(|range| range.start_line);
    ranges.dedup_by_key(|range| range.start_line);
    ranges
}

/// dove patch (vim hooks): locate the innermost tree-sitter syntax object matching `kind`
/// around `offset` across Rust, C/C++, Go, TypeScript/JavaScript, and Python.
fn find_syntax_object(
    tree: &tree_sitter::Tree,
    text: &Rope,
    offset: usize,
    kind: SyntaxObjectKind,
    inner: bool,
) -> Option<Range<usize>> {
    let len = text.len();
    if len == 0 {
        return None;
    }
    let clamped = offset.min(len);
    let mut node = tree.root_node().descendant_for_byte_range(clamped, clamped)?;
    let matched = loop {
        if matches_syntax_object(node, kind) {
            break Some(node);
        }
        let Some(parent) = node.parent() else {
            break None;
        };
        node = parent;
    }?;

    let range = match kind {
        SyntaxObjectKind::Argument => {
            let base = matched.byte_range();
            if inner {
                base
            } else {
                expand_argument_separator(text, base)
            }
        }
        SyntaxObjectKind::Scope => {
            let base = matched.byte_range();
            if inner {
                strip_outer_braces(text, base)
            } else {
                base
            }
        }
        SyntaxObjectKind::Function | SyntaxObjectKind::Class => {
            if !inner {
                matched.byte_range()
            } else {
                let body = matched.child_by_field_name("body").or_else(|| {
                    let mut cursor = matched.walk();
                    matched.named_children(&mut cursor).find(|child| is_scope_node(*child))
                })?;
                strip_outer_braces(text, body.byte_range())
            }
        }
    };

    let start = range.start.min(len);
    let end = range.end.min(len).max(start);
    Some(start..end)
}

fn is_scope_node(node: tree_sitter::Node) -> bool {
    matches!(
        node.kind(),
        "block"
            | "compound_statement"
            | "statement_block"
            | "declaration_list"
            | "field_declaration_list"
            | "enum_variant_list"
            | "match_block"
            | "class_body"
            | "interface_body"
            | "object_type"
            | "suite"
    )
}

fn matches_syntax_object(node: tree_sitter::Node, kind: SyntaxObjectKind) -> bool {
    match kind {
        SyntaxObjectKind::Function => matches!(
            node.kind(),
            "function_item"
                | "closure_expression"
                | "function_definition"
                | "function_declaration"
                | "function_expression"
                | "function"
                | "generator_function_declaration"
                | "generator_function"
                | "method_declaration"
                | "method_definition"
                | "arrow_function"
                | "func_literal"
                | "lambda"
        ),
        SyntaxObjectKind::Class => match node.kind() {
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
                node.child_by_field_name("body").is_some()
            }
            "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "class_definition"
            | "class_declaration"
            | "class"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "type_spec"
            | "type_declaration" => true,
            _ => false,
        },
        SyntaxObjectKind::Argument => {
            if matches!(
                node.kind(),
                "parameter"
                    | "self_parameter"
                    | "parameter_declaration"
                    | "optional_parameter"
                    | "required_parameter"
                    | "rest_parameter"
                    | "default_parameter"
                    | "typed_parameter"
                    | "typed_default_parameter"
                    | "variadic_parameter_declaration"
                    | "keyword_argument"
            ) {
                return true;
            }
            node.is_named()
                && node.parent().is_some_and(|parent| {
                    matches!(
                        parent.kind(),
                        "arguments"
                            | "argument_list"
                            | "parameters"
                            | "formal_parameters"
                            | "parameter_list"
                            | "closure_parameters"
                    )
                })
        }
        SyntaxObjectKind::Scope => is_scope_node(node),
    }
}

fn strip_outer_braces(text: &Rope, range: Range<usize>) -> Range<usize> {
    let start = text.clip_offset(range.start, Bias::Left);
    let end = text.clip_offset(range.end, Bias::Right).max(start);
    if end.saturating_sub(start) >= 2 {
        let slice = text.slice(start..end).to_string();
        if slice.starts_with('{') && slice.ends_with('}') {
            return (start + 1)..(end - 1);
        }
    }
    start..end
}

fn expand_argument_separator(text: &Rope, range: Range<usize>) -> Range<usize> {
    let len = text.len();
    let start = text.clip_offset(range.start, Bias::Left);
    let end = text.clip_offset(range.end, Bias::Right).max(start);

    // Prefer absorbing a trailing `,` + horizontal whitespace.
    let mut after = end;
    let tail_end = text.clip_offset(len.min(end + 32), Bias::Left).max(end);
    let tail = text.slice(end..tail_end).to_string();
    let mut chars = tail.chars().peekable();
    let mut skipped_ws = 0usize;
    while chars.peek().is_some_and(|&c| c == ' ' || c == '\t') {
        skipped_ws += chars.next().unwrap().len_utf8();
    }
    if chars.peek() == Some(&',') {
        after += skipped_ws + 1;
        chars.next();
        while chars.peek().is_some_and(|&c| c == ' ' || c == '\t') {
            after += chars.next().unwrap().len_utf8();
        }
        return start..after;
    }

    // Otherwise, for the final argument, absorb a leading `,` + horizontal whitespace.
    let head_start = text.clip_offset(start.saturating_sub(32), Bias::Right).min(start);
    let head = text.slice(head_start..start).to_string();
    let trimmed = head.trim_end_matches([' ', '\t']);
    if let Some(before_comma) = trimmed.strip_suffix(',') {
        let new_start = head_start + before_comma.len();
        return new_start..end;
    }

    start..end
}
