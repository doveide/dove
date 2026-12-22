//! Mermaid source to the diagram model: `flowchart`/`graph` and
//! `sequenceDiagram`.
//!
//! The parser is strict: a statement it does not understand fails the whole
//! parse (`None`), so the caller shows the source instead of a wrong picture.

use std::collections::HashMap;

/// The direction ranks flow in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    TopDown,
    BottomUp,
    LeftRight,
    RightLeft,
}

impl Direction {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "TD" | "TB" | "v" => Self::TopDown,
            "BT" | "^" => Self::BottomUp,
            "LR" | ">" => Self::LeftRight,
            "RL" | "<" => Self::RightLeft,
            _ => return None,
        })
    }

    /// Ranks advance along x.
    pub fn horizontal(self) -> bool {
        matches!(self, Self::LeftRight | Self::RightLeft)
    }
}

/// A flowchart node's outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `[text]`
    Rect,
    /// `(text)`
    Round,
    /// `([text])`
    Stadium,
    /// `[[text]]`
    Subroutine,
    /// `[(text)]`
    Cylinder,
    /// `((text))`
    Circle,
    /// `(((text)))`
    DoubleCircle,
    /// `{text}`
    Diamond,
    /// `{{text}}`
    Hexagon,
    /// `>text]`
    Asymmetric,
    /// `[/text/]`
    Parallelogram,
    /// `[\text\]`
    ParallelogramAlt,
    /// `[/text\]`
    Trapezoid,
    /// `[\text/]`
    TrapezoidAlt,
}

/// How a link or message line is stroked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    Dotted,
    Thick,
    /// `~~~`: affects layout, draws nothing.
    Invisible,
}

/// What ends a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Head {
    None,
    Arrow,
    Circle,
    Cross,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    /// The first label line, drawn in the mono face.
    pub title: String,
    /// Further label lines (`<br/>`), drawn as smaller captions.
    pub captions: Vec<String>,
    pub shape: Shape,
    /// A class (or `style`) with a fill: drawn in the accent.
    pub highlighted: bool,
    /// The innermost subgraph holding the node.
    pub parent: Option<usize>,
}

/// One end of a link: a node, or a whole subgraph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum End {
    Node(usize),
    Cluster(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: End,
    pub to: End,
    pub label: Option<String>,
    pub style: LineStyle,
    pub start: Head,
    pub end: Head,
    /// Minimum number of ranks the link spans (`-->` 1, `--->` 2, ...).
    pub length: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Subgraph {
    pub id: String,
    pub title: String,
    pub parent: Option<usize>,
    pub direction: Option<Direction>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Flowchart {
    pub direction: Direction,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub subgraphs: Vec<Subgraph>,
    /// Nodes and subgraphs in the order they first appear, which seeds the
    /// layout's ordering so the picture follows the source.
    pub order: Vec<End>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Participant {
    pub id: String,
    pub label: String,
    pub actor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotePlacement {
    LeftOf(usize),
    RightOf(usize),
    Over(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SeqEvent {
    Message {
        from: usize,
        to: usize,
        text: String,
        style: LineStyle,
        start: Head,
        end: Head,
        /// `+`: activates the receiver.
        activate: bool,
        /// `-`: deactivates the sender.
        deactivate: bool,
    },
    Note {
        placement: NotePlacement,
        text: String,
    },
    /// `loop`, `alt`, `opt`, `par`, `critical`, `break`, `rect`.
    BlockStart {
        keyword: String,
        label: String,
    },
    /// `else`, `and`, `option` inside a block.
    BlockSplit {
        keyword: String,
        label: String,
    },
    BlockEnd,
    Activate(usize),
    Deactivate(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub participants: Vec<Participant>,
    pub events: Vec<SeqEvent>,
    pub autonumber: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Flowchart(Flowchart),
    Sequence(Sequence),
}

/// A parsed diagram: its title and body.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub title: Option<String>,
    pub body: Body,
}

/// Parse mermaid source. `None` when the diagram type is unsupported or any
/// statement is invalid.
pub fn parse(src: &str) -> Option<Parsed> {
    let mut lines: Vec<&str> = src.lines().collect();
    let mut title = None;
    let mut front_title = None;

    // YAML front matter: `---` / `title: ...` / `---`.
    let first = lines.iter().position(|l| !l.trim().is_empty())?;
    if lines[first].trim() == "---" {
        let close = lines[first + 1..].iter().position(|l| l.trim() == "---")? + first + 1;
        for line in &lines[first + 1..close] {
            if let Some(value) = line.trim().strip_prefix("title:") {
                front_title = Some(unquote(value.trim()).to_string());
            }
        }
        lines.drain(..=close);
    }

    // Comments, directives and the `%% title:` comment.
    let mut body = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if let Some(comment) = trimmed.strip_prefix("%%") {
            let comment = comment.trim();
            if let Some(value) = strip_prefix_ci(comment, "title:") {
                let value = value.trim();
                if !value.is_empty() {
                    title = Some(value.to_string());
                }
            }
            continue;
        }
        body.push(line);
    }

    let header_at = body.iter().position(|l| !l.trim().is_empty())?;
    let header = body[header_at].trim();
    let keyword = header.split(|c: char| c.is_whitespace() || c == ';').next().unwrap_or_default();
    let rest = &body[header_at + 1..];
    let (body, own_title) = match keyword {
        "flowchart" | "graph" => {
            let (chart, acc_title) = parse_flowchart(&header[keyword.len()..], rest)?;
            (Body::Flowchart(chart), acc_title)
        }
        "sequenceDiagram" => {
            if !header[keyword.len()..].trim().trim_matches(';').is_empty() {
                return None;
            }
            let (seq, seq_title) = parse_sequence(rest)?;
            (Body::Sequence(seq), seq_title)
        }
        _ => return None,
    };
    Some(Parsed { title: title.or(front_title).or(own_title), body })
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &text[prefix.len()..])
}

fn unquote(text: &str) -> &str {
    let text = text.trim();
    for quote in ['"', '\''] {
        if text.len() >= 2 && text.starts_with(quote) && text.ends_with(quote) {
            return &text[1..text.len() - 1];
        }
    }
    text
}

/// Label text as displayed: quotes and markdown-string backticks removed,
/// `<br>` split into lines, other tags dropped and entities decoded.
fn label_lines(raw: &str) -> Vec<String> {
    let mut text = unquote(raw.trim());
    if text.len() >= 2 && text.starts_with('`') && text.ends_with('`') {
        text = &text[1..text.len() - 1];
    }
    let mut lines = vec![String::new()];
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        lines.last_mut().unwrap().push_str(&rest[..open]);
        let tail = &rest[open..];
        let is_tag = tail[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/');
        match tail.find('>').filter(|_| is_tag) {
            Some(close) => {
                let tag = tail[1..close].to_ascii_lowercase();
                let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next();
                if name == Some("br") {
                    lines.push(String::new());
                }
                // Any other tag (`<b>`, `</i>`, `<span ...>`) is styling
                // dove doesn't draw.
                rest = &tail[close + 1..];
            }
            None => {
                lines.last_mut().unwrap().push('<');
                rest = &tail[1..];
            }
        }
    }
    lines.last_mut().unwrap().push_str(rest);
    lines.into_iter().map(|line| decode_entities(line.replace("**", "").trim())).collect()
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['&', '#']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let entity = tail.find(';').filter(|&end| end <= 10).map(|end| (&tail[1..end], end));
        let decoded = entity.and_then(|(name, end)| {
            let ch = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => {
                    let digits = name.strip_prefix('#').unwrap_or(name);
                    let code = if let Some(hex) = digits.strip_prefix(['x', 'X']) {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        digits.parse().ok()?
                    };
                    char::from_u32(code)?
                }
            };
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = &tail[end + 1..];
            }
            None => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Split a flowchart line into `;`-separated statements, ignoring `;` inside
/// quotes, `|...|` edge labels, and brackets (a label's `&amp;`).
fn statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut piped = false;
    let mut depth = 0usize;
    for (at, ch) in line.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '|' if !quoted && depth == 0 => piped = !piped,
            '[' | '(' | '{' if !quoted && !piped => depth += 1,
            ']' | ')' | '}' if !quoted && !piped => depth = depth.saturating_sub(1),
            ';' if !quoted && !piped && depth == 0 => {
                out.push(&line[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Split a sequence diagram line into `;`-separated statements, keeping
/// everything after `:` (message, note or title text) and free-text block
/// headers intact so semicolons inside labels never break the parse.
fn sequence_statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line.trim();
    while !rest.is_empty() {
        let word = first_word(rest);
        if word.starts_with("title:")
            || matches!(word, "title" | "loop" | "alt" | "opt" | "par" | "critical" | "break" | "else" | "and" | "option" | "rect")
        {
            out.push(rest);
            break;
        }
        let mut quoted = false;
        let mut depth = 0usize;
        let mut split_at = None;
        let mut free_text = false;
        for (at, ch) in rest.char_indices() {
            match ch {
                '"' => quoted = !quoted,
                '[' | '(' | '{' if !quoted => depth += 1,
                ']' | ')' | '}' if !quoted => depth = depth.saturating_sub(1),
                ':' if !quoted && depth == 0 => {
                    free_text = true;
                    break;
                }
                ';' if !quoted && depth == 0 => {
                    split_at = Some(at);
                    break;
                }
                _ => {}
            }
        }
        if free_text {
            out.push(rest);
            break;
        }
        match split_at {
            Some(at) => {
                let head = rest[..at].trim();
                if !head.is_empty() {
                    out.push(head);
                }
                rest = rest[at + 1..].trim();
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

fn first_word(stmt: &str) -> &str {
    stmt.split_whitespace().next().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Flowchart
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FlowParser {
    nodes: Vec<Node>,
    index: HashMap<String, usize>,
    edges: Vec<(usize, usize, Link)>,
    subgraphs: Vec<Subgraph>,
    stack: Vec<usize>,
    class_fill: HashMap<String, bool>,
    node_classes: Vec<(String, String)>,
    styled: Vec<String>,
    order: Vec<End>,
    direction: Option<Direction>,
    acc_title: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Link {
    style: LineStyle,
    start: Head,
    end: Head,
    length: usize,
    label: Option<String>,
}

fn parse_flowchart(header_rest: &str, lines: &[&str]) -> Option<(Flowchart, Option<String>)> {
    let mut p = FlowParser::default();
    let mut header = statements(header_rest).into_iter();
    let mut pending: Vec<&str> = Vec::new();
    if let Some(first) = header.next() {
        match Direction::parse(first) {
            Some(dir) => p.direction = Some(dir),
            None => pending.push(first),
        }
    }
    pending.extend(header);
    for stmt in pending {
        p.statement(stmt)?;
    }

    let mut in_descr = false;
    for line in lines {
        if in_descr {
            in_descr = !line.contains('}');
            continue;
        }
        for stmt in statements(line) {
            if stmt.starts_with("accDescr") && stmt.contains('{') && !stmt.contains('}') {
                in_descr = true;
                break;
            }
            p.statement(stmt)?;
        }
    }
    if in_descr || !p.stack.is_empty() {
        return None;
    }
    p.finish()
}

impl FlowParser {
    fn statement(&mut self, stmt: &str) -> Option<()> {
        let word = first_word(stmt);
        let rest = stmt[word.len()..].trim();
        match word {
            "subgraph" => self.subgraph(rest),
            "end" if rest.is_empty() => {
                self.stack.pop()?;
                Some(())
            }
            "direction" => {
                let dir = Direction::parse(rest)?;
                match self.stack.last() {
                    Some(&sg) => self.subgraphs[sg].direction = Some(dir),
                    None => self.direction = Some(dir),
                }
                Some(())
            }
            "classDef" => {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let names = parts.next().filter(|n| !n.is_empty())?;
                let fill = has_fill(parts.next().unwrap_or_default());
                for name in names.split(',') {
                    self.class_fill.insert(name.trim().to_string(), fill);
                }
                Some(())
            }
            "class" => {
                let mut parts = rest.split_whitespace();
                let ids = parts.next()?;
                let classes = parts.next()?;
                if parts.next().is_some() {
                    return None;
                }
                for id in ids.split(',') {
                    for class in classes.split(',') {
                        self.node_classes.push((id.trim().to_string(), class.trim().to_string()));
                    }
                }
                Some(())
            }
            "style" => {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let id = parts.next().filter(|n| !n.is_empty())?;
                if has_fill(parts.next().unwrap_or_default()) {
                    self.styled.push(id.to_string());
                }
                Some(())
            }
            // Link colours and click handlers: interaction and styling dove
            // doesn't draw.
            "linkStyle" | "click" => Some(()),
            _ if word.starts_with("accTitle") => {
                let value = stmt.strip_prefix("accTitle")?.trim_start().strip_prefix(':')?;
                self.acc_title = Some(value.trim().to_string());
                Some(())
            }
            _ if word.starts_with("accDescr") => Some(()),
            _ => self.chain(stmt),
        }
    }

    fn subgraph(&mut self, rest: &str) -> Option<()> {
        let index = self.subgraphs.len();
        let (id, title) = if rest.is_empty() {
            (format!("subgraph{index}"), String::new())
        } else if let Some(open) = rest.find('[') {
            let close = rest.rfind(']').filter(|&c| c > open)?;
            if !rest[close + 1..].trim().is_empty() {
                return None;
            }
            let id = rest[..open].trim();
            if id.is_empty() {
                return None;
            }
            (id.to_string(), label_lines(&rest[open + 1..close]).join(" "))
        } else if rest.starts_with('"') {
            (format!("subgraph{index}"), label_lines(rest).join(" "))
        } else {
            (rest.to_string(), rest.to_string())
        };
        self.subgraphs.push(Subgraph { id, title, parent: self.stack.last().copied(), direction: None });
        self.order.push(End::Cluster(index));
        self.stack.push(index);
        Some(())
    }

    fn mention(&mut self, id: &str, shape: Option<(Shape, Vec<String>)>, class: Option<String>) -> usize {
        let index = match self.index.get(id) {
            Some(&index) => index,
            None => {
                let index = self.nodes.len();
                self.nodes.push(Node {
                    id: id.to_string(),
                    title: id.to_string(),
                    captions: Vec::new(),
                    shape: Shape::Rect,
                    highlighted: false,
                    parent: None,
                });
                self.index.insert(id.to_string(), index);
                self.order.push(End::Node(index));
                index
            }
        };
        let node = &mut self.nodes[index];
        if node.parent.is_none() {
            node.parent = self.stack.last().copied();
        }
        if let Some((shape, mut lines)) = shape {
            node.shape = shape;
            node.title = lines.remove(0);
            node.captions = lines;
        }
        if let Some(class) = class {
            self.node_classes.push((id.to_string(), class));
        }
        index
    }

    /// `a --> b`, `a & b --> c -->|x| d`, or a lone node.
    fn chain(&mut self, stmt: &str) -> Option<()> {
        let chars: Vec<char> = stmt.chars().collect();
        let mut cur = Cursor { s: &chars, i: 0 };
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut links: Vec<Link> = Vec::new();
        loop {
            cur.skip_ws();
            let mut group = vec![self.node(&mut cur)?];
            loop {
                let save = cur.i;
                cur.skip_ws();
                if cur.eat('&') {
                    cur.skip_ws();
                    group.push(self.node(&mut cur)?);
                } else {
                    cur.i = save;
                    break;
                }
            }
            groups.push(group);
            cur.skip_ws();
            if cur.done() {
                break;
            }
            links.push(cur.link()?);
        }
        for (k, link) in links.iter().enumerate() {
            for &a in &groups[k] {
                for &b in &groups[k + 1] {
                    self.edges.push((a, b, link.clone()));
                }
            }
        }
        Some(())
    }

    fn node(&mut self, cur: &mut Cursor) -> Option<usize> {
        let id = cur.id()?;
        let shape = cur.shape()?;
        let class = if cur.eat_str(":::") { Some(cur.id()?) } else { None };
        Some(self.mention(&id, shape, class))
    }

    fn finish(self) -> Option<(Flowchart, Option<String>)> {
        if self.nodes.is_empty() && self.subgraphs.is_empty() {
            return None;
        }
        let cluster_of: HashMap<&str, usize> = self.subgraphs.iter().enumerate().map(|(i, sg)| (sg.id.as_str(), i)).collect();
        // Nodes named like a subgraph stand for the subgraph itself.
        let mut ends = Vec::with_capacity(self.nodes.len());
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for node in self.nodes {
            match cluster_of.get(node.id.as_str()) {
                Some(&sg) => ends.push(End::Cluster(sg)),
                None => {
                    ends.push(End::Node(nodes.len()));
                    nodes.push(node);
                }
            }
        }
        drop(cluster_of);
        let edges = self
            .edges
            .into_iter()
            .map(|(a, b, link)| Edge {
                from: ends[a],
                to: ends[b],
                label: link.label,
                style: link.style,
                start: link.start,
                end: link.end,
                length: link.length,
            })
            .collect();
        let order = self
            .order
            .into_iter()
            .filter_map(|end| match end {
                End::Node(i) => matches!(ends[i], End::Node(_)).then_some(ends[i]),
                cluster => Some(cluster),
            })
            .collect();
        for node in &mut nodes {
            node.highlighted = self.styled.contains(&node.id)
                || self.node_classes.iter().any(|(id, class)| *id == node.id && self.class_fill.get(class).copied().unwrap_or(false));
        }
        Some((
            Flowchart { direction: self.direction.unwrap_or(Direction::TopDown), nodes, edges, subgraphs: self.subgraphs, order },
            self.acc_title,
        ))
    }
}

fn has_fill(props: &str) -> bool {
    props.split([',', ';']).any(|prop| {
        let mut kv = prop.splitn(2, ':');
        let key = kv.next().unwrap_or_default().trim();
        let value = kv.next().unwrap_or_default().trim();
        key == "fill" && !value.is_empty() && value != "none" && value != "transparent"
    })
}

struct Cursor<'a> {
    s: &'a [char],
    i: usize,
}

fn is_id_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn starts_with(&self, text: &str) -> bool {
        for (k, c) in (self.i..).zip(text.chars()) {
            if self.s.get(k) != Some(&c) {
                return false;
            }
        }
        true
    }

    fn eat_str(&mut self, text: &str) -> bool {
        if self.starts_with(text) {
            self.i += text.chars().count();
            true
        } else {
            false
        }
    }

    fn count(&mut self, c: char) -> usize {
        let start = self.i;
        while self.peek() == Some(c) {
            self.i += 1;
        }
        self.i - start
    }

    /// A node id: letters, digits, `_`, and `-` between them.
    fn id(&mut self) -> Option<String> {
        let start = self.i;
        while let Some(c) = self.peek() {
            if is_id_char(c) || (c == '-' && self.i > start && self.peek_at(1).is_some_and(is_id_char)) {
                self.i += 1;
            } else {
                break;
            }
        }
        (self.i > start).then(|| self.s[start..self.i].iter().collect())
    }

    /// An optional shape and its label after a node id. `Some(None)` when the
    /// node has no shape here; `None` on malformed text.
    fn shape(&mut self) -> Option<Option<(Shape, Vec<String>)>> {
        const SHAPES: &[(&str, &[(&str, Shape)])] = &[
            ("(((", &[(")))", Shape::DoubleCircle)]),
            ("((", &[("))", Shape::Circle)]),
            ("([", &[("])", Shape::Stadium)]),
            ("[[", &[("]]", Shape::Subroutine)]),
            ("[(", &[(")]", Shape::Cylinder)]),
            ("{{", &[("}}", Shape::Hexagon)]),
            ("[/", &[("/]", Shape::Parallelogram), ("\\]", Shape::Trapezoid)]),
            ("[\\", &[("\\]", Shape::ParallelogramAlt), ("/]", Shape::TrapezoidAlt)]),
            ("(", &[(")", Shape::Round)]),
            ("[", &[("]", Shape::Rect)]),
            ("{", &[("}", Shape::Diamond)]),
            (">", &[("]", Shape::Asymmetric)]),
        ];
        let save = self.i;
        self.skip_ws();
        // `>` is only an opener when glued to the id.
        if self.peek() == Some('>') && self.i != save {
            self.i = save;
            return Some(None);
        }
        let Some((open, closers)) = SHAPES.iter().find(|(open, _)| self.starts_with(open)) else {
            self.i = save;
            return Some(None);
        };
        self.i += open.chars().count();
        let text_start = self.i;
        self.skip_ws();
        if self.peek() == Some('"') {
            self.i += 1;
            let start = self.i;
            while self.peek().is_some_and(|c| c != '"') {
                self.i += 1;
            }
            let text: String = self.s[start..self.i].iter().collect();
            self.eat('"').then_some(())?;
            self.skip_ws();
            let &(close, shape) = closers.iter().find(|(close, _)| self.starts_with(close))?;
            self.i += close.chars().count();
            return Some(Some((shape, label_lines(&text))));
        }
        self.i = text_start;
        // The first closer wins; the text runs up to it.
        let mut k = self.i;
        while k < self.s.len() {
            let probe = Cursor { s: self.s, i: k };
            if let Some(&(close, shape)) = closers.iter().find(|(close, _)| probe.starts_with(close)) {
                let text: String = self.s[self.i..k].iter().collect();
                if text.trim().is_empty() {
                    return None;
                }
                self.i = k + close.chars().count();
                return Some(Some((shape, label_lines(&text))));
            }
            k += 1;
        }
        None
    }

    fn head_char(&self) -> Option<Head> {
        match self.peek()? {
            'o' if !self.peek_at(1).is_some_and(is_id_char) => Some(Head::Circle),
            'x' if !self.peek_at(1).is_some_and(is_id_char) => Some(Head::Cross),
            _ => None,
        }
    }

    /// A link between nodes, with its optional `|label|`.
    fn link(&mut self) -> Option<Link> {
        let start = if self.eat('<') {
            Head::Arrow
        } else if matches!(self.peek(), Some('o' | 'x')) && matches!(self.peek_at(1), Some('-' | '=' | '.')) {
            let head = if self.peek() == Some('o') { Head::Circle } else { Head::Cross };
            self.i += 1;
            head
        } else {
            Head::None
        };
        let mut link = match self.peek()? {
            '-' if self.peek_at(1) == Some('.') => self.dotted(start)?,
            '-' => self.ruled('-', LineStyle::Solid, start)?,
            '=' => self.ruled('=', LineStyle::Thick, start)?,
            '~' => {
                let n = self.count('~');
                (n >= 3).then_some(())?;
                Link { style: LineStyle::Invisible, start: Head::None, end: Head::None, length: n - 2, label: None }
            }
            _ => return None,
        };
        let save = self.i;
        self.skip_ws();
        if self.eat('|') {
            let begin = self.i;
            while self.peek().is_some_and(|c| c != '|') {
                self.i += 1;
            }
            let text: String = self.s[begin..self.i].iter().collect();
            self.eat('|').then_some(())?;
            link.label = Some(label_lines(&text).join(" ")).filter(|l| !l.is_empty());
        } else {
            self.i = save;
        }
        Some(link)
    }

    /// `-->`, `---`, `--o`, `-- text -->` and the `=` (thick) forms.
    fn ruled(&mut self, c: char, style: LineStyle, start: Head) -> Option<Link> {
        let n = self.count(c);
        if n < 2 {
            return None;
        }
        if let Some(link) = self.ruled_end(n, style, start) {
            return Some(link);
        }
        if n != 2 {
            return None;
        }
        // `-- text -->`: the text runs to the closing run.
        let begin = self.i;
        while !self.done() {
            if self.peek() == Some(c) && self.peek_at(1) == Some(c) {
                let text: String = self.s[begin..self.i].iter().collect();
                let n = self.count(c);
                let mut link = self.ruled_end(n, style, start)?;
                let text = label_lines(&text).join(" ");
                (!text.is_empty()).then_some(())?;
                link.label = Some(text);
                return Some(link);
            }
            self.i += 1;
        }
        None
    }

    fn ruled_end(&mut self, n: usize, style: LineStyle, start: Head) -> Option<Link> {
        if self.eat('>') {
            return Some(Link { style, start, end: Head::Arrow, length: n - 1, label: None });
        }
        if let Some(end) = self.head_char() {
            self.i += 1;
            return Some(Link { style, start, end, length: n - 1, label: None });
        }
        (n >= 3).then(|| Link { style, start, end: Head::None, length: n - 2, label: None })
    }

    /// `-.->`, `-.-`, `-..->` and `-. text .->`.
    fn dotted(&mut self, start: Head) -> Option<Link> {
        self.eat('-');
        let dots = self.count('.');
        let closing = |this: &mut Self, dots: usize| -> Option<Link> {
            this.eat('-').then_some(())?;
            let end = if this.eat('>') {
                Head::Arrow
            } else if let Some(head) = this.head_char() {
                this.i += 1;
                head
            } else {
                Head::None
            };
            Some(Link { style: LineStyle::Dotted, start, end, length: dots.max(1), label: None })
        };
        if self.peek() == Some('-') {
            return closing(self, dots);
        }
        if dots != 1 {
            return None;
        }
        let begin = self.i;
        while !self.done() {
            if self.peek() == Some('.') && matches!(self.peek_at(1), Some('-' | '.')) {
                let text: String = self.s[begin..self.i].iter().collect();
                let dots = self.count('.');
                let mut link = closing(self, dots)?;
                let text = label_lines(&text).join(" ");
                (!text.is_empty()).then_some(())?;
                link.label = Some(text);
                return Some(link);
            }
            self.i += 1;
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Sequence
// ---------------------------------------------------------------------------

#[derive(Default)]
struct SeqParser {
    participants: Vec<Participant>,
    events: Vec<SeqEvent>,
    autonumber: bool,
    title: Option<String>,
    /// Open blocks; `false` for `box`, which draws nothing.
    blocks: Vec<bool>,
}

const ARROWS: &[(&str, LineStyle, Head, Head)] = &[
    ("<<-->>", LineStyle::Dotted, Head::Arrow, Head::Arrow),
    ("<<->>", LineStyle::Solid, Head::Arrow, Head::Arrow),
    ("-->>", LineStyle::Dotted, Head::None, Head::Arrow),
    ("->>", LineStyle::Solid, Head::None, Head::Arrow),
    ("--x", LineStyle::Dotted, Head::None, Head::Cross),
    ("-x", LineStyle::Solid, Head::None, Head::Cross),
    ("--)", LineStyle::Dotted, Head::None, Head::Arrow),
    ("-)", LineStyle::Solid, Head::None, Head::Arrow),
    ("-->", LineStyle::Dotted, Head::None, Head::None),
    ("->", LineStyle::Solid, Head::None, Head::None),
];

fn parse_sequence(lines: &[&str]) -> Option<(Sequence, Option<String>)> {
    let mut p = SeqParser::default();
    for line in lines {
        for stmt in sequence_statements(line) {
            p.statement(stmt)?;
        }
    }
    if !p.blocks.is_empty() || p.participants.is_empty() {
        return None;
    }
    Some((Sequence { participants: p.participants, events: p.events, autonumber: p.autonumber }, p.title))
}

impl SeqParser {
    fn participant(&mut self, id: &str) -> Option<usize> {
        let id = id.trim();
        if id.is_empty() || id.contains(char::is_whitespace) {
            return None;
        }
        Some(match self.participants.iter().position(|p| p.id == id) {
            Some(i) => i,
            None => {
                self.participants.push(Participant { id: id.to_string(), label: id.to_string(), actor: false });
                self.participants.len() - 1
            }
        })
    }

    fn statement(&mut self, stmt: &str) -> Option<()> {
        let stmt = stmt.strip_prefix("create ").map(str::trim).unwrap_or(stmt);
        let word = first_word(stmt);
        let rest = stmt[word.len()..].trim();
        match word {
            "participant" | "actor" => {
                let (id, label) = match rest.find(" as ") {
                    Some(at) => (&rest[..at], Some(rest[at + 4..].trim())),
                    None => (rest, None),
                };
                let index = self.participant(id)?;
                let p = &mut self.participants[index];
                p.actor = word == "actor";
                if let Some(label) = label {
                    p.label = label_lines(label).join(" ");
                }
                Some(())
            }
            "autonumber" => {
                self.autonumber = true;
                Some(())
            }
            _ if word == "title" || word.starts_with("title:") => {
                let tail = stmt.strip_prefix("title").unwrap_or_default().trim_start();
                let value = tail.strip_prefix(':').unwrap_or(tail).trim();
                self.title = Some(value.to_string());
                Some(())
            }
            "activate" | "deactivate" => {
                let p = self.participant(rest)?;
                self.events.push(if word == "activate" { SeqEvent::Activate(p) } else { SeqEvent::Deactivate(p) });
                Some(())
            }
            "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" => {
                self.blocks.push(true);
                let label = if word == "rect" { String::new() } else { label_lines(rest).join(" ") };
                self.events.push(SeqEvent::BlockStart { keyword: word.to_string(), label });
                Some(())
            }
            "box" => {
                self.blocks.push(false);
                Some(())
            }
            "else" | "and" | "option" => {
                (*self.blocks.last()?).then_some(())?;
                self.events.push(SeqEvent::BlockSplit { keyword: word.to_string(), label: label_lines(rest).join(" ") });
                Some(())
            }
            "end" if rest.is_empty() => {
                if self.blocks.pop()? {
                    self.events.push(SeqEvent::BlockEnd);
                }
                Some(())
            }
            // Lifeline ends and links are interaction dove doesn't draw.
            "destroy" | "link" | "links" => Some(()),
            _ if word.eq_ignore_ascii_case("note") => self.note(rest),
            _ => self.message(stmt),
        }
    }

    fn note(&mut self, rest: &str) -> Option<()> {
        let (head, text) = rest.split_once(':')?;
        let head = head.trim();
        let placement = if let Some(who) = strip_prefix_ci(head, "right of ") {
            NotePlacement::RightOf(self.participant(who)?)
        } else if let Some(who) = strip_prefix_ci(head, "left of ") {
            NotePlacement::LeftOf(self.participant(who)?)
        } else {
            let who = strip_prefix_ci(head, "over ")?;
            match who.split_once(',') {
                Some((a, b)) => {
                    let (a, b) = (self.participant(a)?, self.participant(b)?);
                    NotePlacement::Over(a.min(b), a.max(b))
                }
                None => {
                    let a = self.participant(who)?;
                    NotePlacement::Over(a, a)
                }
            }
        };
        self.events.push(SeqEvent::Note { placement, text: label_lines(text).join("\n") });
        Some(())
    }

    fn message(&mut self, stmt: &str) -> Option<()> {
        let (at, &(arrow, style, start, end)) = stmt
            .char_indices()
            .filter(|&(at, _)| at > 0)
            .find_map(|(at, _)| ARROWS.iter().find(|(a, ..)| stmt[at..].starts_with(a)).map(|a| (at, a)))?;
        let from = self.participant(&stmt[..at])?;
        let mut rest = stmt[at + arrow.len()..].trim_start();
        let mut activate = false;
        let mut deactivate = false;
        if let Some(r) = rest.strip_prefix('+') {
            activate = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix('-') {
            deactivate = true;
            rest = r;
        }
        let (to, text) = rest.split_once(':')?;
        let to = self.participant(to)?;
        self.events.push(SeqEvent::Message { from, to, text: label_lines(text).join("\n"), style, start, end, activate, deactivate });
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn flow(src: &str) -> Flowchart {
        match parse(src).expect("parses").body {
            Body::Flowchart(chart) => chart,
            other => panic!("not a flowchart: {other:?}"),
        }
    }

    fn node<'a>(chart: &'a Flowchart, id: &str) -> &'a Node {
        chart.nodes.iter().find(|n| n.id == id).expect("node exists")
    }

    fn index(chart: &Flowchart, id: &str) -> End {
        End::Node(chart.nodes.iter().position(|n| n.id == id).expect("node exists"))
    }

    #[test]
    fn directions() {
        for (src, dir) in [
            ("flowchart TD\nA", Direction::TopDown),
            ("flowchart TB\nA", Direction::TopDown),
            ("graph LR\nA", Direction::LeftRight),
            ("graph RL;\nA", Direction::RightLeft),
            ("flowchart BT\nA", Direction::BottomUp),
            ("flowchart\nA", Direction::TopDown),
        ] {
            assert_eq!(flow(src).direction, dir, "{src}");
        }
    }

    #[test]
    fn shapes() {
        let chart = flow(
            "flowchart LR\n\
             a[rect]\nb(round)\nc([stadium])\nd[[sub]]\ne[(db)]\nf((circle))\ng{decide}\nh{{hex}}\ni>flag]\n\
             j(((double)))\nk[/para/]\nl[\\alt\\]\nm[/trap\\]\nn[\\trap alt/]\no",
        );
        let expect = [
            ("a", Shape::Rect, "rect"),
            ("b", Shape::Round, "round"),
            ("c", Shape::Stadium, "stadium"),
            ("d", Shape::Subroutine, "sub"),
            ("e", Shape::Cylinder, "db"),
            ("f", Shape::Circle, "circle"),
            ("g", Shape::Diamond, "decide"),
            ("h", Shape::Hexagon, "hex"),
            ("i", Shape::Asymmetric, "flag"),
            ("j", Shape::DoubleCircle, "double"),
            ("k", Shape::Parallelogram, "para"),
            ("l", Shape::ParallelogramAlt, "alt"),
            ("m", Shape::Trapezoid, "trap"),
            ("n", Shape::TrapezoidAlt, "trap alt"),
            ("o", Shape::Rect, "o"),
        ];
        for (id, shape, title) in expect {
            let n = node(&chart, id);
            assert_eq!((n.shape, n.title.as_str()), (shape, title), "{id}");
        }
    }

    #[test]
    fn quoted_label_with_caption() {
        let chart = flow("flowchart LR\nA[\"debounce = 80 ms<br/>used by GutterWatcher\"]\nB[\"a (b) [c]\"]");
        let a = node(&chart, "A");
        assert_eq!(a.title, "debounce = 80 ms");
        assert_eq!(a.captions, vec!["used by GutterWatcher".to_string()]);
        assert_eq!(node(&chart, "B").title, "a (b) [c]");
        let c = flow("graph TD\nC[one<br>two<br />three &amp; <b>four</b>]");
        assert_eq!(c.nodes[0].title, "one");
        assert_eq!(c.nodes[0].captions, vec!["two".to_string(), "three & four".to_string()]);
    }

    #[test]
    fn link_kinds() {
        let chart = flow(
            "flowchart LR\nA --> B\nB --- C\nC -.-> D\nD ==> E\nE -- yes --> F\nF -->|no| G\nG -. maybe .-> H\nH == sure ==> I\n\
             I ---> J\nJ ~~~ K\nK <--> L\nL --o M\nM --x N\nN -.- O\nO === P",
        );
        let e = &chart.edges;
        assert_eq!(e.len(), 15);
        let kinds: Vec<_> = e.iter().map(|e| (e.style, e.start, e.end, e.label.as_deref(), e.length)).collect();
        assert_eq!(
            kinds,
            vec![
                (LineStyle::Solid, Head::None, Head::Arrow, None, 1),
                (LineStyle::Solid, Head::None, Head::None, None, 1),
                (LineStyle::Dotted, Head::None, Head::Arrow, None, 1),
                (LineStyle::Thick, Head::None, Head::Arrow, None, 1),
                (LineStyle::Solid, Head::None, Head::Arrow, Some("yes"), 1),
                (LineStyle::Solid, Head::None, Head::Arrow, Some("no"), 1),
                (LineStyle::Dotted, Head::None, Head::Arrow, Some("maybe"), 1),
                (LineStyle::Thick, Head::None, Head::Arrow, Some("sure"), 1),
                (LineStyle::Solid, Head::None, Head::Arrow, None, 2),
                (LineStyle::Invisible, Head::None, Head::None, None, 1),
                (LineStyle::Solid, Head::Arrow, Head::Arrow, None, 1),
                (LineStyle::Solid, Head::None, Head::Circle, None, 1),
                (LineStyle::Solid, Head::None, Head::Cross, None, 1),
                (LineStyle::Dotted, Head::None, Head::None, None, 1),
                (LineStyle::Thick, Head::None, Head::None, None, 1),
            ]
        );
    }

    #[test]
    fn glued_links_and_hyphenated_ids() {
        let chart = flow("graph LR\nnode-1-->b-.->c==>d---e");
        assert_eq!(chart.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["node-1", "b", "c", "d", "e"]);
        assert_eq!(chart.edges.len(), 4);
        assert_eq!(chart.edges[1].style, LineStyle::Dotted);
    }

    #[test]
    fn chains_and_fan_out() {
        let chart = flow("flowchart TD\na --> b --> c\na & b --> d & e");
        let pairs: Vec<_> = chart.edges.iter().map(|e| (e.from, e.to)).collect();
        let (a, b, c, d, e) = (index(&chart, "a"), index(&chart, "b"), index(&chart, "c"), index(&chart, "d"), index(&chart, "e"));
        assert_eq!(pairs, vec![(a, b), (b, c), (a, d), (a, e), (b, d), (b, e)]);
    }

    #[test]
    fn labelled_chain_with_shapes() {
        let chart = flow("flowchart LR\nA[\".dove/settings.toml<br/>project · 80 ms\"] -->|else| B[settings.json] -- else --> C(default)");
        assert_eq!(chart.edges.len(), 2);
        assert_eq!(chart.edges[0].label.as_deref(), Some("else"));
        assert_eq!(chart.edges[1].label.as_deref(), Some("else"));
        assert_eq!(node(&chart, "C").shape, Shape::Round);
        assert_eq!(node(&chart, "A").captions, vec!["project · 80 ms".to_string()]);
    }

    #[test]
    fn subgraphs() {
        let chart = flow(
            "flowchart LR\nsubgraph outer [Outer box]\n  direction TB\n  a --> b\n  subgraph inner\n    c\n  end\nend\nx --> a\nouter --> y",
        );
        assert_eq!(chart.subgraphs.len(), 2);
        assert_eq!(chart.subgraphs[0].title, "Outer box");
        assert_eq!(chart.subgraphs[0].id, "outer");
        assert_eq!(chart.subgraphs[0].direction, Some(Direction::TopDown));
        assert_eq!(chart.subgraphs[1].parent, Some(0));
        assert_eq!(node(&chart, "a").parent, Some(0));
        assert_eq!(node(&chart, "c").parent, Some(1));
        assert_eq!(node(&chart, "x").parent, None);
        // `outer` is the subgraph, not a node.
        assert!(chart.nodes.iter().all(|n| n.id != "outer"));
        let last = chart.edges.last().unwrap();
        assert_eq!(last.from, End::Cluster(0));
        assert_eq!(last.to, index(&chart, "y"));
        assert_eq!(chart.order[0], End::Cluster(0));
    }

    #[test]
    fn classes_highlight() {
        let chart = flow(
            "flowchart LR\nclassDef hot fill:#f96,stroke:#333\nclassDef cold stroke:#333\na:::hot --> b --> c --> d\nclass c hot\nclass b cold\nstyle d fill:#ccc",
        );
        assert!(node(&chart, "a").highlighted);
        assert!(!node(&chart, "b").highlighted);
        assert!(node(&chart, "c").highlighted);
        assert!(node(&chart, "d").highlighted);
    }

    #[test]
    fn titles() {
        let parsed = parse("%% title: How the debounce is resolved\nflowchart LR\nA --> B").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("How the debounce is resolved"));
        let parsed = parse("---\ntitle: Front\n---\ngraph TD\nA").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Front"));
        let parsed = parse("graph TD\n%% a comment\nA --> B").unwrap();
        assert_eq!(parsed.title, None);
    }

    #[test]
    fn semicolons_and_comments() {
        let chart = flow("graph TD; A-->B; B-->C;\n%% ignored\n%%{init: {}}%%\nC-->|x; y|D");
        assert_eq!(chart.edges.len(), 3);
        assert_eq!(chart.edges[2].label.as_deref(), Some("x; y"));
    }

    #[test]
    fn sequence_semicolons_inside_labels() {
        let parsed = parse(
            "sequenceDiagram\n\
             title: patch; boot\n\
             participant L as Loader; participant E as Entry\n\
             L->>E: ep(): write mov rax,...; push rax; ret\n\
             Note over L,E: restore .text; resume\n\
             loop fault; emulate\n\
             E-->>L: handle; continue\n\
             end",
        )
        .expect("parses sequence with semicolons in labels");
        assert_eq!(parsed.title.as_deref(), Some("patch; boot"));
        let compact_title = parse("sequenceDiagram\ntitle:boot; init\nA->>B: ok").expect("parses compact title:");
        assert_eq!(compact_title.title.as_deref(), Some("boot; init"));
        let Body::Sequence(seq) = parsed.body else { panic!() };
        assert_eq!(seq.participants.len(), 2);
        assert!(matches!(
            &seq.events[0],
            SeqEvent::Message { text, .. } if text == "ep(): write mov rax,...; push rax; ret"
        ));
        assert!(matches!(
            &seq.events[1],
            SeqEvent::Note { text, .. } if text == "restore .text; resume"
        ));
        assert!(matches!(
            &seq.events[2],
            SeqEvent::BlockStart { keyword, label } if keyword == "loop" && label == "fault; emulate"
        ));
        assert!(matches!(
            &seq.events[3],
            SeqEvent::Message { text, .. } if text == "handle; continue"
        ));
    }

    #[test]
    fn errors() {
        for src in [
            "",
            "pie\n\"a\": 1",
            "flowchart TD\nA -> B",
            "flowchart TD\nsubgraph s\nA",
            "flowchart TD\nend",
            "flowchart TD\nA[unclosed",
            "flowchart TD\nA --> ",
            "flowchart TD\nA B",
            "flowchart TD",
            "flowchart TD\ndirection XY",
        ] {
            assert!(parse(src).is_none(), "{src:?} should fail");
        }
    }

    #[test]
    fn sequence() {
        let parsed = parse(
            "sequenceDiagram\ntitle Keystroke\nparticipant B as Buffer\nactor U\nautonumber\nU->>+B: type<br/>a key\nB-->>-U: ok\nB-xB: self\nNote over U,B: shared\nloop every frame\nB->U: paint\nend\nalt yes\nU-)B: a\nelse no\nU--)B: b\nend\nactivate U\ndeactivate U",
        )
        .unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Keystroke"));
        let Body::Sequence(seq) = parsed.body else { panic!() };
        assert!(seq.autonumber);
        assert_eq!(seq.participants.len(), 2);
        assert_eq!(seq.participants[0].label, "Buffer");
        assert!(seq.participants[1].actor);
        match &seq.events[0] {
            SeqEvent::Message { from, to, text, activate, end, .. } => {
                assert_eq!((*from, *to, text.as_str(), *activate, *end), (1, 0, "type\na key", true, Head::Arrow));
            }
            other => panic!("{other:?}"),
        }
        match &seq.events[1] {
            SeqEvent::Message { style, deactivate, .. } => assert_eq!((*style, *deactivate), (LineStyle::Dotted, true)),
            other => panic!("{other:?}"),
        }
        assert!(matches!(seq.events[2], SeqEvent::Message { from: 0, to: 0, end: Head::Cross, .. }));
        assert!(matches!(seq.events[3], SeqEvent::Note { placement: NotePlacement::Over(0, 1), .. }));
        assert!(matches!(&seq.events[4], SeqEvent::BlockStart { keyword, .. } if keyword == "loop"));
        assert!(seq.events.iter().any(|e| matches!(e, SeqEvent::BlockSplit { keyword, .. } if keyword == "else")));
        assert!(matches!(seq.events.last(), Some(SeqEvent::Deactivate(1))));
        assert!(parse("sequenceDiagram\nA->>B: x\nloop y").is_none());
        assert!(parse("sequenceDiagram\nA=>B: x").is_none());
    }
}
