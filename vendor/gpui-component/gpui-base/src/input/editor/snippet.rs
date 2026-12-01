//! dove patch (completion): LSP snippet syntax and the tabstop bookkeeping of
//! an inserted snippet.
//!
//! This module is plain text logic with no editor types, so it can be tested
//! on its own. [`super::snippet_session`] drives it from the editor.
//!
//! Grammar (LSP 3.17, "Snippet Syntax"):
//!
//! ```text
//! any         ::= tabstop | placeholder | choice | variable | text
//! tabstop     ::= '$' int | '${' int '}' | '${' int transform '}'
//! placeholder ::= '${' int ':' any '}'
//! choice      ::= '${' int '|' text (',' text)* '|}'
//! variable    ::= '$' var | '${' var '}' | '${' var ':' any '}' | '${' var transform '}'
//! transform   ::= '/' regex '/' (format | text)+ '/' options
//! ```
//!
//! Anything that does not parse is literal text, as in VS Code.

use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use regex::{Captures, Regex, RegexBuilder};

/// A parsed snippet: the text to insert and where its tabstops sit in it.
#[derive(Clone, Debug)]
pub(crate) struct Snippet {
    pub(crate) text: String,
    /// Navigation order: `$1`, `$2`, ... ascending, the final tabstop (`$0`)
    /// last. There is always a final tabstop; without an explicit `$0` it is
    /// the end of the text.
    pub(crate) tabstops: Vec<Tabstop>,
}

#[derive(Clone, Debug)]
pub(crate) struct Tabstop {
    /// Every place this tabstop appears (the placeholder and its mirrors),
    /// ascending by start, as byte ranges into [`Snippet::text`].
    pub(crate) occurrences: Vec<Occurrence>,
    /// Values offered by a choice tabstop (`${1|a,b|}`), empty otherwise.
    pub(crate) choices: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Occurrence {
    pub(crate) range: Range<usize>,
    /// A mirror with a transform (`${1/(.*)/${1:/upcase}/}`) shows the
    /// transformed value of its tabstop and is rewritten when the tabstop is
    /// left instead of being edited along with it.
    pub(crate) transform: Option<Rc<Transform>>,
}

impl Snippet {
    /// Parse snippet syntax.
    ///
    /// `resolve` answers variable values (`$TM_SELECTED_TEXT`). `None` marks
    /// a variable as unknown: as in VS Code, an unknown variable becomes a
    /// placeholder holding its default, or its name when it has none.
    pub(crate) fn parse(source: &str, resolve: &mut dyn FnMut(&str) -> Option<String>) -> Self {
        let mut parser = Parser { src: source, pos: 0 };
        let mut nodes = parser.parse_nodes(false);

        let mut next_index = max_index(&nodes) + 1;
        resolve_variables(&mut nodes, resolve, &mut next_index);

        let mut definitions = BTreeMap::new();
        collect_definitions(&nodes, &mut definitions);
        fill_mirrors(&mut nodes, &definitions);
        let values: BTreeMap<u32, String> = definitions
            .iter()
            .map(|(index, definition)| {
                (*index, plain_text(&definition.children, &definition.choices))
            })
            .collect();

        let mut builder = Builder::default();
        render(&nodes, &values, &mut builder);
        Self::from_stops(builder.text, builder.stops, &definitions)
    }

    /// Plain text, with only the final tabstop at its end.
    pub(crate) fn plain(text: &str) -> Self {
        Self::from_stops(text.to_string(), Vec::new(), &BTreeMap::new())
    }

    fn from_stops(
        text: String,
        stops: Vec<(u32, Occurrence)>,
        definitions: &BTreeMap<u32, Definition>,
    ) -> Self {
        let mut grouped: BTreeMap<u32, Vec<Occurrence>> = BTreeMap::new();
        for (index, occurrence) in stops {
            grouped.entry(index).or_default().push(occurrence);
        }
        let final_occurrences = grouped.remove(&0).unwrap_or_else(|| {
            vec![Occurrence {
                range: text.len()..text.len(),
                transform: None,
            }]
        });
        let tabstops = grouped
            .into_iter()
            .chain(std::iter::once((0, final_occurrences)))
            .map(|(index, mut occurrences)| {
                occurrences.sort_by_key(|occurrence| occurrence.range.start);
                Tabstop {
                    occurrences,
                    choices: definitions
                        .get(&index)
                        .map(|definition| definition.choices.clone())
                        .unwrap_or_default(),
                }
            })
            .collect();
        Self { text, tabstops }
    }

    /// True when the snippet has nothing to navigate: only the final tabstop.
    /// Inserting it is placing the cursor(s) there, no session needed.
    pub(crate) fn is_trivial(&self) -> bool {
        self.tabstops.len() == 1 && self.tabstops[0].choices.is_empty()
    }

    /// The final tabstop's first range: where the cursor ends up.
    pub(crate) fn final_range(&self) -> Range<usize> {
        self.tabstops
            .last()
            .and_then(|tabstop| tabstop.occurrences.first())
            .map(|occurrence| occurrence.range.clone())
            .unwrap_or(self.text.len()..self.text.len())
    }

    /// Fit the text into the line it is inserted on: every line after the
    /// first is prefixed with `line_indent`, and leading tabs become
    /// `indent_unit`. Tabstop ranges follow the text.
    pub(crate) fn adjust_indentation(&mut self, line_indent: &str, indent_unit: &str) {
        if !self.text.contains('\n') && !self.text.starts_with('\t') {
            return;
        }
        let mut text = String::with_capacity(self.text.len() + line_indent.len() * 4);
        // `map[i]` is where old byte `i` lands, after any indentation inserted
        // in front of it.
        let mut map = vec![0usize; self.text.len() + 1];
        // In the whitespace a line starts with, where tabs are converted.
        let mut leading = true;
        let mut after_newline = false;
        for (i, ch) in self.text.char_indices() {
            if after_newline {
                text.push_str(line_indent);
            }
            map[i] = text.len();
            if leading && ch == '\t' {
                text.push_str(indent_unit);
            } else {
                text.push(ch);
                leading = ch == '\n' || (leading && ch == ' ');
            }
            after_newline = ch == '\n';
            for j in i + 1..i + ch.len_utf8() {
                map[j] = text.len();
            }
        }
        if after_newline {
            text.push_str(line_indent);
        }
        map[self.text.len()] = text.len();
        for tabstop in &mut self.tabstops {
            for occurrence in &mut tabstop.occurrences {
                occurrence.range = map[occurrence.range.start]..map[occurrence.range.end];
            }
        }
        self.text = text;
    }
}

/// A regex transform applied to a variable or a mirror.
#[derive(Debug)]
pub(crate) struct Transform {
    regex: Regex,
    format: Vec<FormatItem>,
    global: bool,
}

#[derive(Clone, Debug)]
enum FormatItem {
    Text(String),
    Group {
        index: usize,
        case: Option<Case>,
        if_value: Option<String>,
        if_empty: Option<String>,
    },
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Upcase,
    Downcase,
    Capitalize,
    Camelcase,
    Pascalcase,
}

impl Transform {
    pub(crate) fn apply(&self, value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut last = 0;
        for captures in self.regex.captures_iter(value) {
            let Some(matched) = captures.get(0) else {
                continue;
            };
            out.push_str(&value[last..matched.start()]);
            for item in &self.format {
                item.render(&captures, &mut out);
            }
            last = matched.end();
            if !self.global {
                break;
            }
        }
        out.push_str(&value[last..]);
        out
    }
}

impl FormatItem {
    fn render(&self, captures: &Captures, out: &mut String) {
        match self {
            FormatItem::Text(text) => out.push_str(text),
            FormatItem::Group {
                index,
                case,
                if_value,
                if_empty,
            } => {
                let value = captures.get(*index).map_or("", |group| group.as_str());
                if if_value.is_some() || if_empty.is_some() {
                    let branch = if value.is_empty() { if_empty } else { if_value };
                    out.push_str(branch.as_deref().unwrap_or(""));
                } else {
                    match case {
                        None => out.push_str(value),
                        Some(case) => out.push_str(&case.apply(value)),
                    }
                }
            }
        }
    }
}

impl Case {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "upcase" => Case::Upcase,
            "downcase" => Case::Downcase,
            "capitalize" => Case::Capitalize,
            "camelcase" => Case::Camelcase,
            "pascalcase" => Case::Pascalcase,
            _ => return None,
        })
    }

    fn apply(self, value: &str) -> String {
        fn capitalize(word: &str) -> String {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
        fn words(value: &str) -> impl Iterator<Item = &str> {
            value
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
        }
        match self {
            Case::Upcase => value.to_uppercase(),
            Case::Downcase => value.to_lowercase(),
            Case::Capitalize => capitalize(value),
            Case::Pascalcase => words(value).map(capitalize).collect(),
            Case::Camelcase => words(value)
                .enumerate()
                .map(|(i, word)| {
                    if i == 0 {
                        let mut chars = word.chars();
                        chars
                            .next()
                            .map(|first| first.to_lowercase().chain(chars).collect())
                            .unwrap_or_default()
                    } else {
                        capitalize(word)
                    }
                })
                .collect(),
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Text(String),
    Tabstop {
        index: u32,
        children: Vec<Node>,
        choices: Vec<String>,
        transform: Option<Rc<Transform>>,
    },
    Variable {
        name: String,
        default: Option<Vec<Node>>,
        transform: Option<Rc<Transform>>,
    },
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.src[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    /// Text up to an unescaped `}` (inside a placeholder) or the end.
    fn parse_nodes(&mut self, in_placeholder: bool) -> Vec<Node> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(byte) = self.peek() {
            match byte {
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next @ (b'$' | b'}' | b'\\')) => {
                            text.push(next as char);
                            self.pos += 1;
                        }
                        _ => text.push('\\'),
                    }
                }
                b'$' => {
                    let start = self.pos;
                    match self.parse_dollar() {
                        Some(node) => {
                            if !text.is_empty() {
                                nodes.push(Node::Text(std::mem::take(&mut text)));
                            }
                            nodes.push(node);
                        }
                        None => {
                            self.pos = start + 1;
                            text.push('$');
                        }
                    }
                }
                b'}' if in_placeholder => break,
                _ => text.extend(self.next_char()),
            }
        }
        if !text.is_empty() {
            nodes.push(Node::Text(text));
        }
        nodes
    }

    fn parse_int(&mut self) -> Option<u32> {
        let start = self.pos;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
        }
        self.src[start..self.pos].parse().ok()
    }

    fn parse_var_name(&mut self) -> Option<String> {
        let start = self.pos;
        if !self
            .peek()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        {
            return None;
        }
        while self
            .peek()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
        {
            self.pos += 1;
        }
        Some(self.src[start..self.pos].to_string())
    }

    /// At a `$`. `None` when what follows is not snippet syntax; the caller
    /// then rewinds and keeps the `$` as text.
    fn parse_dollar(&mut self) -> Option<Node> {
        self.pos += 1;
        if let Some(index) = self.parse_int() {
            return Some(Node::Tabstop {
                index,
                children: Vec::new(),
                choices: Vec::new(),
                transform: None,
            });
        }
        if let Some(name) = self.parse_var_name() {
            return Some(Node::Variable {
                name,
                default: None,
                transform: None,
            });
        }
        if !self.eat(b'{') {
            return None;
        }
        if let Some(index) = self.parse_int() {
            let mut children = Vec::new();
            let mut choices = Vec::new();
            let mut transform = None;
            if self.eat(b':') {
                children = self.parse_nodes(true);
            } else if self.eat(b'|') {
                choices = self.parse_choices()?;
                return Some(Node::Tabstop {
                    index,
                    children,
                    choices,
                    transform,
                });
            } else if self.eat(b'/') {
                transform = Some(Rc::new(self.parse_transform()?));
            }
            if !self.eat(b'}') {
                return None;
            }
            return Some(Node::Tabstop {
                index,
                children,
                choices,
                transform,
            });
        }
        let name = self.parse_var_name()?;
        let mut default = None;
        let mut transform = None;
        if self.eat(b':') {
            default = Some(self.parse_nodes(true));
        } else if self.eat(b'/') {
            transform = Some(Rc::new(self.parse_transform()?));
        }
        if !self.eat(b'}') {
            return None;
        }
        Some(Node::Variable {
            name,
            default,
            transform,
        })
    }

    /// After `${n|`, through the closing `|}`.
    fn parse_choices(&mut self) -> Option<Vec<String>> {
        let mut choices = Vec::new();
        let mut current = String::new();
        loop {
            match self.peek()? {
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next @ (b',' | b'|' | b'\\' | b'$' | b'}')) => {
                            current.push(next as char);
                            self.pos += 1;
                        }
                        _ => current.push('\\'),
                    }
                }
                b',' => {
                    self.pos += 1;
                    choices.push(std::mem::take(&mut current));
                }
                b'|' => {
                    self.pos += 1;
                    if !self.eat(b'}') {
                        return None;
                    }
                    choices.push(current);
                    return Some(choices);
                }
                _ => current.extend(self.next_char()),
            }
        }
    }

    /// After the first `/` of a transform, up to (not including) its `}`.
    fn parse_transform(&mut self) -> Option<Transform> {
        let mut pattern = String::new();
        loop {
            match self.peek()? {
                b'\\' => {
                    self.pos += 1;
                    if self.eat(b'/') {
                        pattern.push('/');
                    } else {
                        pattern.push('\\');
                        pattern.extend(self.next_char());
                    }
                }
                b'/' => {
                    self.pos += 1;
                    break;
                }
                _ => pattern.extend(self.next_char()),
            }
        }

        let mut format = Vec::new();
        let mut text = String::new();
        loop {
            match self.peek()? {
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next @ (b'/' | b'$' | b'\\' | b'}')) => {
                            text.push(next as char);
                            self.pos += 1;
                        }
                        _ => text.push('\\'),
                    }
                }
                b'/' => {
                    self.pos += 1;
                    break;
                }
                b'$' => {
                    let start = self.pos;
                    match self.parse_format_group() {
                        Some(item) => {
                            if !text.is_empty() {
                                format.push(FormatItem::Text(std::mem::take(&mut text)));
                            }
                            format.push(item);
                        }
                        None => {
                            self.pos = start + 1;
                            text.push('$');
                        }
                    }
                }
                _ => text.extend(self.next_char()),
            }
        }
        if !text.is_empty() {
            format.push(FormatItem::Text(text));
        }

        let options_start = self.pos;
        while self.peek().is_some_and(|byte| byte != b'}') {
            self.pos += 1;
        }
        let options = &self.src[options_start..self.pos];
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(options.contains('i'))
            .multi_line(options.contains('m'))
            .build()
            .ok()?;
        Some(Transform {
            regex,
            format,
            global: options.contains('g'),
        })
    }

    /// `$n`, `${n}`, `${n:/case}`, `${n:+if}`, `${n:?if:else}`, `${n:-else}`
    /// or `${n:else}`, at the `$`.
    fn parse_format_group(&mut self) -> Option<FormatItem> {
        self.pos += 1;
        let group = |index, case, if_value, if_empty| FormatItem::Group {
            index,
            case,
            if_value,
            if_empty,
        };
        if let Some(index) = self.parse_int() {
            return Some(group(index as usize, None, None, None));
        }
        if !self.eat(b'{') {
            return None;
        }
        let index = self.parse_int()? as usize;
        if self.eat(b'}') {
            return Some(group(index, None, None, None));
        }
        if !self.eat(b':') {
            return None;
        }
        let item = if self.eat(b'/') {
            let name = self.parse_var_name()?;
            group(index, Some(Case::parse(&name)?), None, None)
        } else if self.eat(b'+') {
            group(index, None, Some(self.parse_format_text(false)?), None)
        } else if self.eat(b'?') {
            let if_value = self.parse_format_text(true)?;
            if !self.eat(b':') {
                return None;
            }
            group(index, None, Some(if_value), Some(self.parse_format_text(false)?))
        } else {
            self.eat(b'-');
            group(index, None, None, Some(self.parse_format_text(false)?))
        };
        self.eat(b'}').then_some(item)
    }

    /// Conditional text inside a format group, up to `}` (or `:` when
    /// `stop_at_colon`), not consuming it.
    fn parse_format_text(&mut self, stop_at_colon: bool) -> Option<String> {
        let mut text = String::new();
        loop {
            match self.peek()? {
                b'\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some(next @ (b'}' | b':' | b'\\')) => {
                            text.push(next as char);
                            self.pos += 1;
                        }
                        _ => text.push('\\'),
                    }
                }
                b'}' => return Some(text),
                b':' if stop_at_colon => return Some(text),
                _ => text.extend(self.next_char()),
            }
        }
    }
}

fn max_index(nodes: &[Node]) -> u32 {
    nodes
        .iter()
        .map(|node| match node {
            Node::Text(_) => 0,
            Node::Tabstop {
                index, children, ..
            } => (*index).max(max_index(children)),
            Node::Variable { default, .. } => default.as_deref().map_or(0, max_index),
        })
        .max()
        .unwrap_or(0)
}

/// Replace variables by their values; unknown ones become placeholders.
fn resolve_variables(
    nodes: &mut Vec<Node>,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
    next_index: &mut u32,
) {
    let mut resolved = Vec::with_capacity(nodes.len());
    for node in nodes.drain(..) {
        match node {
            Node::Variable {
                name,
                default,
                transform,
            } => {
                let value = resolve(&name);
                if let Some(transform) = transform {
                    resolved.push(Node::Text(transform.apply(value.as_deref().unwrap_or(""))));
                    continue;
                }
                match (value, default) {
                    (Some(value), Some(mut default)) if value.is_empty() => {
                        resolve_variables(&mut default, resolve, next_index);
                        resolved.extend(default);
                    }
                    (Some(value), _) => resolved.push(Node::Text(value)),
                    (None, default) => {
                        let mut children = default.unwrap_or_else(|| vec![Node::Text(name)]);
                        resolve_variables(&mut children, resolve, next_index);
                        resolved.push(Node::Tabstop {
                            index: *next_index,
                            children,
                            choices: Vec::new(),
                            transform: None,
                        });
                        *next_index += 1;
                    }
                }
            }
            Node::Tabstop {
                index,
                mut children,
                choices,
                transform,
            } => {
                resolve_variables(&mut children, resolve, next_index);
                resolved.push(Node::Tabstop {
                    index,
                    children,
                    choices,
                    transform,
                });
            }
            text => resolved.push(text),
        }
    }
    *nodes = resolved;
}

/// What the first tabstop of an index with a value says: every other
/// occurrence of that index mirrors it.
#[derive(Clone, Debug)]
struct Definition {
    children: Vec<Node>,
    choices: Vec<String>,
}

fn collect_definitions(nodes: &[Node], definitions: &mut BTreeMap<u32, Definition>) {
    for node in nodes {
        if let Node::Tabstop {
            index,
            children,
            choices,
            transform,
        } = node
        {
            if transform.is_none()
                && (!children.is_empty() || !choices.is_empty())
                && !definitions.contains_key(index)
            {
                definitions.insert(
                    *index,
                    Definition {
                        children: children.clone(),
                        choices: choices.clone(),
                    },
                );
            }
            collect_definitions(children, definitions);
        }
    }
}

/// Give empty mirrors their tabstop's value. Copied children are not walked
/// again, so a tabstop that mirrors itself cannot recurse.
fn fill_mirrors(nodes: &mut [Node], definitions: &BTreeMap<u32, Definition>) {
    for node in nodes {
        if let Node::Tabstop {
            index,
            children,
            choices,
            transform,
        } = node
        {
            if transform.is_none() && children.is_empty() && choices.is_empty() {
                if let Some(definition) = definitions.get(index) {
                    *children = match definition.choices.first() {
                        Some(choice) => vec![Node::Text(choice.clone())],
                        None => definition.children.clone(),
                    };
                }
            } else {
                fill_mirrors(children, definitions);
            }
        }
    }
}

/// The text `nodes` render to, for a transform's input.
fn plain_text(nodes: &[Node], choices: &[String]) -> String {
    if let Some(choice) = choices.first() {
        return choice.clone();
    }
    let mut text = String::new();
    for node in nodes {
        match node {
            Node::Text(value) => text.push_str(value),
            Node::Tabstop {
                children,
                choices,
                transform: None,
                ..
            } => text.push_str(&plain_text(children, choices)),
            Node::Tabstop { .. } | Node::Variable { .. } => {}
        }
    }
    text
}

#[derive(Default)]
struct Builder {
    text: String,
    stops: Vec<(u32, Occurrence)>,
}

fn render(nodes: &[Node], values: &BTreeMap<u32, String>, builder: &mut Builder) {
    for node in nodes {
        match node {
            Node::Text(text) => builder.text.push_str(text),
            Node::Tabstop {
                index,
                children,
                choices,
                transform,
            } => {
                let start = builder.text.len();
                if let Some(transform) = transform {
                    let value = values.get(index).map_or("", String::as_str);
                    builder.text.push_str(&transform.apply(value));
                } else if let Some(choice) = choices.first() {
                    builder.text.push_str(choice);
                } else {
                    render(children, values, builder);
                }
                builder.stops.push((
                    *index,
                    Occurrence {
                        range: start..builder.text.len(),
                        transform: transform.clone(),
                    },
                ));
            }
            // Resolved before rendering.
            Node::Variable { .. } => {}
        }
    }
}

/// The tabstops of inserted snippets, kept in step with later edits.
///
/// Several snippets (one per cursor) share one session: tabstop `n` of each
/// copy is one stop, so moving to it selects it in every copy.
#[derive(Debug)]
pub(crate) struct SnippetSession {
    tabstops: Vec<SessionTabstop>,
    active: usize,
    /// The extent of each inserted copy; a cursor outside all of them has
    /// left the snippet.
    bounds: Vec<Range<usize>>,
}

#[derive(Debug)]
struct SessionTabstop {
    /// `None` once an edit swallowed the occurrence (a nested placeholder
    /// typed over with its parent).
    occurrences: Vec<(Option<Range<usize>>, Option<Rc<Transform>>)>,
    choices: Vec<String>,
}

impl SnippetSession {
    /// Start a session over `copies`: `(offset the snippet text starts at in
    /// the document, snippet)`. Every copy must come from the same snippet
    /// source, so their tabstops line up. The first tabstop is active.
    pub(crate) fn new(copies: &[(usize, &Snippet)]) -> Self {
        let Some((_, first)) = copies.first() else {
            return Self {
                tabstops: Vec::new(),
                active: 0,
                bounds: Vec::new(),
            };
        };
        let tabstops = (0..first.tabstops.len())
            .map(|ix| SessionTabstop {
                occurrences: copies
                    .iter()
                    .flat_map(|(offset, snippet)| {
                        snippet.tabstops[ix].occurrences.iter().map(move |occurrence| {
                            (
                                Some(
                                    offset + occurrence.range.start
                                        ..offset + occurrence.range.end,
                                ),
                                occurrence.transform.clone(),
                            )
                        })
                    })
                    .collect(),
                choices: first.tabstops[ix].choices.clone(),
            })
            .collect();
        Self {
            tabstops,
            active: 0,
            bounds: copies
                .iter()
                .map(|(offset, snippet)| *offset..offset + snippet.text.len())
                .collect(),
        }
    }

    /// Ranges to select for the active tabstop: its editable occurrences,
    /// ascending.
    pub(crate) fn active_ranges(&self) -> Vec<Range<usize>> {
        self.tabstops
            .get(self.active)
            .map(|tabstop| {
                tabstop
                    .occurrences
                    .iter()
                    .filter(|(_, transform)| transform.is_none())
                    .filter_map(|(range, _)| range.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn active_choices(&self) -> &[String] {
        self.tabstops
            .get(self.active)
            .map_or(&[], |tabstop| tabstop.choices.as_slice())
    }

    /// True when the active tabstop is the final one, which ends the session.
    pub(crate) fn is_at_final(&self) -> bool {
        self.active + 1 >= self.tabstops.len()
    }

    /// Whether `offset` lies within an inserted copy (ends included).
    pub(crate) fn contains(&self, offset: usize) -> bool {
        self.bounds
            .iter()
            .any(|bound| bound.start <= offset && offset <= bound.end)
    }

    /// Whether `range` lies within an occurrence of the active tabstop.
    pub(crate) fn active_contains(&self, range: &Range<usize>) -> bool {
        self.active_ranges()
            .iter()
            .any(|active| active.start <= range.start && range.end <= active.end)
    }

    /// Move to the next (or previous) tabstop that still has a place in the
    /// document. Returns false, without moving, when there is none.
    pub(crate) fn step(&mut self, forward: bool) -> bool {
        let mut ix = self.active;
        loop {
            ix = if forward {
                ix + 1
            } else {
                match ix.checked_sub(1) {
                    Some(ix) => ix,
                    None => return false,
                }
            };
            let Some(tabstop) = self.tabstops.get(ix) else {
                return false;
            };
            let is_final = ix + 1 == self.tabstops.len();
            if is_final || tabstop.occurrences.iter().any(|(range, _)| range.is_some()) {
                self.active = ix;
                return true;
            }
        }
    }

    /// Rewrites for the transformed mirrors of the active tabstop, from the
    /// text of its first editable occurrence. `slice` reads the document.
    pub(crate) fn transform_edits(
        &self,
        slice: impl Fn(Range<usize>) -> String,
    ) -> Vec<(Range<usize>, String)> {
        let Some(tabstop) = self.tabstops.get(self.active) else {
            return Vec::new();
        };
        if tabstop.occurrences.iter().all(|(_, transform)| transform.is_none()) {
            return Vec::new();
        }
        let Some(value) = tabstop
            .occurrences
            .iter()
            .find(|(range, transform)| range.is_some() && transform.is_none())
            .and_then(|(range, _)| range.clone())
            .map(&slice)
        else {
            return Vec::new();
        };
        tabstop
            .occurrences
            .iter()
            .filter_map(|(range, transform)| {
                let transformed = transform.as_ref()?.apply(&value);
                let range = range.clone()?;
                (slice(range.clone()) != transformed).then_some((range, transformed))
            })
            .collect()
    }

    /// Splice a session for a snippet inserted into the active tabstop in
    /// place of that tabstop, so its stops come next, then the outer ones.
    pub(crate) fn merge(&mut self, nested: SnippetSession) {
        let at = self.active;
        self.tabstops
            .splice(at..(at + 1).min(self.tabstops.len()), nested.tabstops);
        self.bounds.extend(nested.bounds);
    }

    /// Keep every range in step with replacing `edit` by `new_len` bytes.
    ///
    /// The active tabstop, and placeholders around it, grow with text typed
    /// at their edges; anything else stays put or moves aside.
    pub(crate) fn adjust_for_edit(&mut self, edit: &Range<usize>, new_len: usize) {
        let active = self.active_ranges();
        let encloses_active = |range: &Range<usize>| {
            active
                .iter()
                .any(|inner| range.start <= inner.start && inner.end <= range.end)
        };
        for (ix, tabstop) in self.tabstops.iter_mut().enumerate() {
            for (range, _) in &mut tabstop.occurrences {
                if let Some(current) = range.as_ref() {
                    let inclusive = ix == self.active || encloses_active(current);
                    *range = adjust_range(current.clone(), edit, new_len, inclusive);
                }
            }
        }
        for bound in &mut self.bounds {
            if let Some(adjusted) = adjust_range(bound.clone(), edit, new_len, true) {
                *bound = adjusted;
            }
        }
    }
}

/// Where `range` ends up after `edit` is replaced by `new_len` bytes; `None`
/// when the edit replaced all of it. An `inclusive` range takes in text
/// inserted at either edge.
pub(crate) fn adjust_range(
    range: Range<usize>,
    edit: &Range<usize>,
    new_len: usize,
    inclusive: bool,
) -> Option<Range<usize>> {
    let (a, b) = (edit.start, edit.end);
    let shift = |offset: usize| offset + new_len - (b - a);
    let insertion = a == b;
    if b < range.start || (b == range.start && (!insertion || !inclusive)) {
        return Some(shift(range.start)..shift(range.end));
    }
    if a > range.end || (a == range.end && (!insertion || !inclusive)) {
        return Some(range);
    }
    if range.start <= a && b <= range.end {
        return Some(range.start..shift(range.end));
    }
    if a <= range.start && range.end <= b {
        return None;
    }
    if a < range.start {
        // The edit took the front of the range.
        Some(a + new_len..shift(range.end))
    } else {
        // The edit took the back of the range.
        Some(range.start..if inclusive { a + new_len } else { a })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Snippet {
        Snippet::parse(source, &mut |name| match name {
            "TM_SELECTED_TEXT" => Some(String::new()),
            "TM_CURRENT_WORD" => Some("hello_world".to_string()),
            _ => None,
        })
    }

    /// The text of every occurrence, tabstop by tabstop in navigation order.
    fn stops(snippet: &Snippet) -> Vec<Vec<&str>> {
        snippet
            .tabstops
            .iter()
            .map(|tabstop| {
                tabstop
                    .occurrences
                    .iter()
                    .map(|occurrence| &snippet.text[occurrence.range.clone()])
                    .collect()
            })
            .collect()
    }

    #[test]
    fn tabstops_placeholders_and_the_final_stop() {
        let snippet = parse("fn ${1:name}($2) {\n\t$0\n}");
        assert_eq!(snippet.text, "fn name() {\n\t\n}");
        assert_eq!(stops(&snippet), vec![vec!["name"], vec![""], vec![""]]);
        assert_eq!(snippet.final_range(), 13..13);
        assert!(!snippet.is_trivial());
    }

    #[test]
    fn a_missing_final_stop_is_the_end() {
        let snippet = parse("foo(${1})");
        assert_eq!(snippet.text, "foo()");
        assert_eq!(snippet.final_range(), 5..5);
        assert!(parse("foo($0)").is_trivial());
        assert_eq!(parse("foo($0)").final_range(), 4..4);
    }

    #[test]
    fn mirrors_take_the_placeholder_value_wherever_it_is() {
        let snippet = parse("$1 = ${1:x}; ${1}");
        assert_eq!(snippet.text, "x = x; x");
        assert_eq!(stops(&snippet)[0], vec!["x", "x", "x"]);
    }

    #[test]
    fn nested_placeholders() {
        let snippet = parse("${1:foo(${2:bar})}");
        assert_eq!(snippet.text, "foo(bar)");
        assert_eq!(stops(&snippet), vec![vec!["foo(bar)"], vec!["bar"], vec![""]]);
    }

    #[test]
    fn choices_insert_the_first_and_keep_all() {
        let snippet = parse("${1|one,t\\,wo,three|} $1");
        assert_eq!(snippet.text, "one one");
        assert_eq!(snippet.tabstops[0].choices, vec!["one", "t,wo", "three"]);
        assert_eq!(stops(&snippet)[0], vec!["one", "one"]);
    }

    #[test]
    fn escapes_and_stray_dollars_are_text() {
        assert_eq!(parse(r"\$1 \} \\ $ ${ }").text, r"$1 } \ $ ${ }");
        assert_eq!(parse("${1:a").text, "${1:a");
        assert_eq!(parse(r"a\nb").text, r"a\nb");
    }

    #[test]
    fn variables_resolve_default_or_become_placeholders() {
        let snippet = parse("$TM_CURRENT_WORD ${TM_SELECTED_TEXT:sel} $UNKNOWN ${OTHER:def} $1");
        assert_eq!(snippet.text, "hello_world sel UNKNOWN def ");
        assert_eq!(
            stops(&snippet),
            vec![vec![""], vec!["UNKNOWN"], vec!["def"], vec![""]]
        );
    }

    #[test]
    fn variable_and_mirror_transforms() {
        assert_eq!(
            parse("${TM_CURRENT_WORD/(.*)_(.*)/${2:/upcase}-${1:/capitalize}/}").text,
            "WORLD-Hello"
        );
        assert_eq!(parse("${TM_CURRENT_WORD/o/0/g}").text, "hell0_w0rld");
        assert_eq!(parse("${TM_CURRENT_WORD/o/0/}").text, "hell0_world");
        assert_eq!(
            parse("${TM_CURRENT_WORD/(.*)/${1:/pascalcase} ${1:/camelcase}/}").text,
            "HelloWorld helloWorld"
        );
        assert_eq!(parse("${TM_CURRENT_WORD/(x)?.*/${1:?yes:no}/}").text, "no");
        assert_eq!(parse("${TM_CURRENT_WORD/(h)?.*/${1:+yes}/}").text, "yes");

        let snippet = parse("${1:abc} ${1/(.*)/${1:/upcase}/}");
        assert_eq!(snippet.text, "abc ABC");
        assert!(snippet.tabstops[0].occurrences[1].transform.is_some());
    }

    #[test]
    fn indentation_follows_the_line() {
        let mut snippet = parse("if $1 {\n\t$0\n}");
        snippet.adjust_indentation("    ", "  ");
        assert_eq!(snippet.text, "if  {\n      \n    }");
        assert_eq!(stops(&snippet), vec![vec![""], vec![""]]);
        assert_eq!(snippet.tabstops[0].occurrences[0].range, 3..3);
        assert_eq!(snippet.final_range(), 12..12);

        let mut plain = Snippet::plain("a\nb");
        plain.adjust_indentation("\t", "\t");
        assert_eq!(plain.text, "a\n\tb");
        assert_eq!(plain.final_range(), 4..4);
    }

    #[test]
    fn adjust_range_rules() {
        // Before, after, inside.
        assert_eq!(adjust_range(5..8, &(1..2), 3, false), Some(7..10));
        assert_eq!(adjust_range(5..8, &(9..9), 1, false), Some(5..8));
        assert_eq!(adjust_range(5..8, &(6..7), 0, false), Some(5..7));
        // Insertions at the edges grow only an inclusive range.
        assert_eq!(adjust_range(5..8, &(8..8), 1, true), Some(5..9));
        assert_eq!(adjust_range(5..8, &(8..8), 1, false), Some(5..8));
        assert_eq!(adjust_range(5..8, &(5..5), 1, true), Some(5..9));
        assert_eq!(adjust_range(5..8, &(5..5), 1, false), Some(6..9));
        assert_eq!(adjust_range(5..5, &(5..5), 2, true), Some(5..7));
        // Typing over a selected placeholder keeps it, and drops one nested in it.
        assert_eq!(adjust_range(5..8, &(5..8), 1, true), Some(5..6));
        assert_eq!(adjust_range(6..7, &(5..8), 1, false), None);
        // Partial overlaps.
        assert_eq!(adjust_range(5..8, &(3..6), 1, false), Some(4..6));
        assert_eq!(adjust_range(5..8, &(7..9), 1, false), Some(5..7));
    }

    #[test]
    fn a_session_walks_the_stops_and_edits_mirrors_together() {
        let snippet = parse("${1:a} + $1 = ${2:b}");
        assert_eq!(snippet.text, "a + a = b");
        let mut session = SnippetSession::new(&[(10, &snippet)]);
        assert_eq!(session.active_ranges(), vec![10..11, 14..15]);

        // Typing "xy" over both selected mirrors (descending, as batches apply).
        session.adjust_for_edit(&(14..15), 2);
        session.adjust_for_edit(&(10..11), 2);
        assert_eq!(session.active_ranges(), vec![10..12, 15..17]);
        assert!(session.contains(20));

        assert!(session.step(true));
        assert_eq!(session.active_ranges(), vec![20..21]);
        assert!(session.step(true));
        assert!(session.is_at_final());
        assert_eq!(session.active_ranges(), vec![21..21]);
        assert!(!session.step(true));
        assert!(session.step(false));
        assert!(session.step(false));
        assert!(!session.step(false));
    }

    #[test]
    fn swallowed_stops_are_skipped_and_copies_share_stops() {
        let snippet = parse("${1:f(${2:x})}$3");
        let mut session = SnippetSession::new(&[(0, &snippet), (20, &snippet)]);
        assert_eq!(session.active_ranges(), vec![0..4, 20..24]);
        session.adjust_for_edit(&(20..24), 1);
        session.adjust_for_edit(&(0..4), 1);
        assert_eq!(session.active_ranges(), vec![0..1, 17..18]);
        assert!(session.step(true));
        assert_eq!(session.active_ranges(), vec![1..1, 18..18]);
    }

    #[test]
    fn transformed_mirrors_update_when_leaving() {
        let snippet = parse("${1:ab} ${1/(.*)/${1:/upcase}/}");
        let mut session = SnippetSession::new(&[(0, &snippet)]);
        assert_eq!(session.active_ranges(), vec![0..2]);
        let document = "abc AB";
        session.adjust_for_edit(&(2..2), 1);
        let edits = session.transform_edits(|range| document[range].to_string());
        assert_eq!(edits, vec![(4..6, "ABC".to_string())]);
    }

    #[test]
    fn merging_puts_nested_stops_next() {
        let outer = parse("foo($1, $2)");
        let mut session = SnippetSession::new(&[(0, &outer)]);
        session.adjust_for_edit(&(4..4), 6);
        let inner = parse("bar(${1:x})");
        session.merge(SnippetSession::new(&[(4, &inner)]));
        assert_eq!(session.active_ranges(), vec![8..9]);
        assert!(session.step(true));
        assert_eq!(session.active_ranges(), vec![10..10]);
        assert!(session.step(true));
        assert_eq!(session.active_ranges(), vec![12..12]);
        assert!(session.step(true));
        assert!(session.is_at_final());
        assert_eq!(session.active_ranges(), vec![13..13]);
    }
}
