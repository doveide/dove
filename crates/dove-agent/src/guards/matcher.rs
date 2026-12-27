//! Pattern guards compiled, gated and matched as the response streams.
//!
//! A regex condition is a lazy DFA stepped one byte at a time over each
//! stream (a text block, a thinking block, each section of a call's
//! introduced text): every byte is looked at once per condition, whatever
//! the chunking, and a match is known one byte after it ends (at the end
//! of the block for one that ends it). A condition the DFA can't follow (a
//! Unicode word boundary next to non-ASCII text) falls back to searching
//! from the start of the current line. The "all of" lookahead idiom,
//! `(?=[\s\S]*A)(?=[\s\S]*B)`, is a conjunction of streamed conditions;
//! other look-around isn't supported (reported when the guard loads).

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agent_model::{GuardKind, GuardStream};
use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use regex::Regex;
use regex_automata::{
    Anchored,
    hybrid::{
        LazyStateID,
        dfa::{Cache, DFA},
    },
    util::start,
};

use super::{
    Sample, TestMatch, TestOutcome, ast,
    spec::{Guard, InterruptMode, split_tokens},
    stream_args::{ArgEvent, ArgStream},
};

/// Bytes of excerpt context on each side of a match.
const EXCERPT_CONTEXT: usize = 60;
const EXCERPT_MATCH_MAX: usize = 120;
/// How far back the excerpt of a streamed match is looked for.
const EXCERPT_WINDOW: usize = 4096;
/// A lazy DFA's transition cache per stream.
const DFA_CACHE: usize = 256 * 1024;

/// One regex of a condition.
pub(crate) struct Part {
    dfa: Arc<DFA>,
    regex: Regex,
}

/// A condition: all its parts match (one, unless it is the lookahead
/// conjunction).
pub(crate) struct Condition {
    source: String,
    parts: Vec<Part>,
}

/// `(?ims)`-style leading flags, kept for every conjunct.
fn leading_flags(source: &str) -> (&str, &str) {
    if let Some(rest) = source.strip_prefix("(?")
        && let Some(end) = rest.find(')')
        && !rest[..end].is_empty()
        && rest[..end].chars().all(|ch| ch.is_ascii_alphabetic())
    {
        return (&source[..end + 3], &source[end + 3..]);
    }
    ("", source)
}

/// The bodies of `(?=[\s\S]*BODY)…` when that is all `source` is.
fn lookahead_conjunction(source: &str) -> Option<Vec<&str>> {
    const PREFIXES: [&str; 3] = [r"(?=[\s\S]*", r"(?=[^]*", r"(?=[\S\s]*"];
    let mut bodies = Vec::new();
    let mut offset = 0;
    while offset < source.len() {
        let rest = &source[offset..];
        let prefix = PREFIXES.iter().find(|prefix| rest.starts_with(**prefix))?;
        if rest[prefix.len()..].starts_with('?') {
            return None;
        }
        // The closing parenthesis of the lookahead.
        let bytes = rest.as_bytes();
        let (mut depth, mut class, mut at, mut end) = (1usize, false, 3usize, None);
        while at < bytes.len() {
            match bytes[at] {
                b'\\' => at += 1,
                b'[' if !class => class = true,
                b']' if class => class = false,
                b'(' if !class => depth += 1,
                b')' if !class => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at);
                        break;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        let end = end?;
        bodies.push(&rest[prefix.len()..end]);
        offset += end + 1;
    }
    (!bodies.is_empty()).then_some(bodies)
}

fn compile_part(pattern: &str) -> Result<Part, String> {
    let regex = Regex::new(pattern).map_err(|error| {
        let lookaround = ["(?=", "(?!", "(?<=", "(?<!"].iter().any(|look| pattern.contains(look));
        if lookaround {
            format!("`{pattern}` uses look-around, which guards don't support (only the `(?=[\\s\\S]*A)(?=[\\s\\S]*B)` \"all of\" form)")
        } else {
            format!("`{pattern}` isn't a valid regex: {error}")
        }
    })?;
    let dfa = DFA::builder()
        .configure(DFA::config().unicode_word_boundary(true).cache_capacity(DFA_CACHE))
        .build(pattern)
        .map_err(|error| format!("`{pattern}` can't be matched as it streams: {error}"))?;
    Ok(Part { dfa: Arc::new(dfa), regex })
}

pub(crate) fn compile_condition(source: &str) -> Result<Condition, String> {
    let (flags, body) = leading_flags(source);
    let parts = match lookahead_conjunction(body) {
        Some(bodies) => bodies.into_iter().map(|body| compile_part(&format!("{flags}{body}"))).collect::<Result<_, _>>()?,
        None => vec![compile_part(source)?],
    };
    Ok(Condition { source: source.to_owned(), parts })
}

/// Which streams a guard reads.
#[derive(Clone, Debug, Default)]
pub(crate) struct Scope {
    text: bool,
    thinking: bool,
    any_tool: bool,
    tools: Vec<(Option<String>, Option<GlobMatcher>)>,
}

fn glob(pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .case_insensitive(true)
        .literal_separator(false)
        .build()
        .map(|glob| glob.compile_matcher())
        .map_err(|error| format!("`{pattern}` isn't a valid glob: {error}"))
}

fn glob_set(patterns: &[String]) -> Result<Option<GlobSet>, String> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob =
            GlobBuilder::new(pattern).case_insensitive(true).build().map_err(|error| format!("`{pattern}` isn't a valid glob: {error}"))?;
        builder.add(glob);
    }
    builder.build().map(Some).map_err(|error| error.to_string())
}

impl Scope {
    pub fn parse(tokens: &[String]) -> Result<Self, String> {
        if tokens.is_empty() {
            return Ok(Self { text: true, thinking: false, any_tool: true, tools: Vec::new() });
        }
        let mut scope = Self::default();
        for token in tokens.iter().flat_map(|token| split_tokens(token)) {
            match token.to_ascii_lowercase().as_str() {
                "text" => scope.text = true,
                "thinking" => scope.thinking = true,
                "tool" | "toolcall" => scope.any_tool = true,
                _ => {
                    let (head, path) = match token.find('(') {
                        Some(open) if token.ends_with(')') => (&token[..open], Some(token[open + 1..token.len() - 1].trim())),
                        _ => (token, None),
                    };
                    let name = match head.strip_prefix("tool").map(|rest| rest.strip_prefix(':')) {
                        Some(Some(name)) => Some(name),
                        Some(None) if head.len() == 4 => None,
                        _ => Some(head),
                    };
                    let name = name.map(str::trim).filter(|name| !name.is_empty());
                    let valid = name.is_none_or(|name| name.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')));
                    if !valid || path.is_some_and(str::is_empty) {
                        return Err(format!("scope token `{token}` isn't text, thinking, tool, or tool:<name>(<glob>)"));
                    }
                    let path = path.map(glob).transpose()?;
                    match (name, path) {
                        (None, None) => scope.any_tool = true,
                        // A guard written before a tool's rename still scopes it.
                        (name, path) => {
                            scope.tools.push((name.map(|name| crate::tools::current_name(&name.to_ascii_lowercase()).to_owned()), path))
                        }
                    }
                }
            }
        }
        Ok(scope)
    }

    /// Whether a stream of `kind` (the tool's name and file for a call) is
    /// read. A call whose file isn't known yet is read by scopes without a
    /// path glob only.
    fn admits(&self, stream: GuardStream, tool: Option<&str>, path: Option<&Path>) -> bool {
        match stream {
            GuardStream::Text => self.text,
            GuardStream::Thinking => self.thinking,
            GuardStream::Tool => {
                self.any_tool
                    || self.tools.iter().any(|(name, glob)| {
                        name.as_deref().is_none_or(|name| Some(name) == tool)
                            && glob.as_ref().is_none_or(|glob| path.is_some_and(|path| path_matches(glob, path)))
                    })
            }
        }
    }

    fn needs_path(&self, tool: &str) -> bool {
        !self.any_tool && !self.tools.iter().any(|(name, glob)| glob.is_none() && name.as_deref().is_none_or(|name| name == tool))
    }
}

/// A glob matches a path, or its file name.
fn path_matches(glob: &GlobMatcher, path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/");
    glob.is_match(&normalized) || normalized.rsplit('/').next().is_some_and(|name| name != normalized && glob.is_match(name))
}

fn set_matches_path(set: &GlobSet, path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/");
    set.is_match(&normalized) || normalized.rsplit('/').next().is_some_and(|name| name != normalized && set.is_match(name))
}

/// Who is acting: what model, gates, role and node globs read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Who {
    /// `provider/id`.
    pub model: String,
    /// `main`, or a subagent's definition, role and name.
    pub roles: Vec<String>,
    /// Its flow node path.
    pub node: Option<String>,
}

/// A guard ready to run.
pub(crate) struct Compiled {
    pub guard: Guard,
    conditions: Vec<Condition>,
    scope: Scope,
    globs: Option<GlobSet>,
    models: Option<GlobSet>,
    roles: Option<GlobSet>,
    nodes: Option<GlobSet>,
}

impl Compiled {
    pub fn new(guard: Guard) -> Result<Self, String> {
        let conditions = guard.condition.iter().map(|source| compile_condition(source)).collect::<Result<Vec<_>, _>>()?;
        let scope = Scope::parse(&guard.scope)?;
        Ok(Self {
            conditions,
            scope,
            globs: glob_set(&guard.globs)?,
            models: glob_set(&guard.models)?,
            roles: glob_set(&guard.roles)?,
            nodes: glob_set(&guard.nodes)?,
            guard,
        })
    }

    /// Whether it watches `who` at all (model, role, node).
    pub fn applies_to(&self, who: &Who) -> Result<(), String> {
        if let Some(models) = &self.models {
            let bare = who.model.rsplit('/').next().unwrap_or(&who.model);
            if !models.is_match(&who.model) && !models.is_match(bare) {
                return Err(format!("not for model {}", who.model));
            }
        }
        if let Some(roles) = &self.roles
            && !who.roles.iter().any(|role| roles.is_match(role.to_lowercase()))
        {
            return Err(format!("not for {}", who.roles.first().map_or("this agent", String::as_str)));
        }
        if let Some(nodes) = &self.nodes
            && !who.node.as_deref().is_some_and(|node| nodes.is_match(node))
        {
            return Err("not for this flow node".into());
        }
        Ok(())
    }

    /// Whether it is matched on the streams: a pattern guard, or a judge
    /// guard whose conditions pre-filter.
    pub fn streams(&self) -> bool {
        matches!(self.guard.kind, GuardKind::Pattern | GuardKind::Judge)
            && (!self.conditions.is_empty() || !self.guard.ast_condition.is_empty())
    }

    /// Whether a stream is read: scope, then the `globs` a call's file must
    /// match (text never has one).
    pub(crate) fn admits(&self, stream: GuardStream, tool: Option<&str>, path: Option<&Path>) -> bool {
        if !self.scope.admits(stream, tool, path) {
            return false;
        }
        match &self.globs {
            None => true,
            Some(globs) => path.is_some_and(|path| set_matches_path(globs, path)),
        }
    }

    /// Whether a call's stream must wait for its file before it is read.
    fn waits_for_path(&self, tool: &str) -> bool {
        self.globs.is_some() || self.scope.needs_path(tool)
    }

    /// Whether a rewind may cut `stream` (else the guard nudges).
    pub fn may_interrupt(&self, stream: GuardStream) -> bool {
        match self.guard.interrupt_mode {
            InterruptMode::Always => true,
            InterruptMode::ProseOnly => stream != GuardStream::Tool,
            InterruptMode::ToolOnly => stream == GuardStream::Tool,
            InterruptMode::Never => false,
        }
    }
}

/// Whether a guard compiles: its conditions, scope and globs (reported when
/// it doesn't, never fatal).
pub(crate) fn validate(guard: &Guard) -> Result<(), String> {
    Compiled::new(guard.clone()).map(drop)
}

/// A pattern guard's match.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Hit {
    /// Index into the scan's guards.
    pub guard: usize,
    pub stream: GuardStream,
    /// The content block it matched in.
    pub block: usize,
    pub excerpt: String,
    pub tool: Option<String>,
    pub path: Option<PathBuf>,
}

/// One condition part followed along a stream.
struct PartState {
    cache: Cache,
    /// `None`: the DFA couldn't start; the regex fallback runs.
    sid: Option<LazyStateID>,
    /// The byte offset the match ended at.
    matched: Option<usize>,
    /// The DFA quit (non-ASCII next to a Unicode `\b`): searched by regex
    /// from the start of the line holding this offset on.
    fallback: Option<usize>,
}

impl PartState {
    fn new(part: &Part) -> Self {
        let mut cache = part.dfa.create_cache();
        let config = start::Config::new().anchored(Anchored::No);
        match part.dfa.start_state(&mut cache, &config) {
            Ok(sid) => Self { cache, sid: Some(sid), matched: None, fallback: None },
            Err(_) => Self { cache, sid: None, matched: None, fallback: Some(0) },
        }
    }

    /// Step over `buffer[from..]`.
    fn feed(&mut self, part: &Part, buffer: &str, from: usize) {
        if self.matched.is_some() {
            return;
        }
        if self.fallback.is_none()
            && let Some(mut current) = self.sid
        {
            let bytes = buffer.as_bytes();
            for (at, &byte) in bytes.iter().enumerate().skip(from) {
                match part.dfa.next_state(&mut self.cache, current, byte) {
                    Ok(sid) if sid.is_match() => {
                        self.matched = Some(at);
                        return;
                    }
                    Ok(sid) if sid.is_quit() => {
                        self.fallback = Some(at);
                        break;
                    }
                    Ok(sid) => current = sid,
                    Err(_) => {
                        self.fallback = Some(at);
                        break;
                    }
                }
            }
            self.sid = Some(current);
            if self.fallback.is_none() {
                return;
            }
        }
        // The fallback: from the start of the line where it was.
        let since = self.fallback.unwrap_or(0).min(buffer.len());
        let line_start = buffer[..floor(buffer, since)].rfind('\n').map_or(0, |at| at + 1);
        if let Some(found) = part.regex.find(&buffer[line_start..]) {
            self.matched = Some(line_start + found.end());
            return;
        }
        // Next time, from the last line.
        self.fallback = Some(buffer.rfind('\n').map_or(line_start, |at| at + 1).max(line_start));
    }

    /// The end of the stream.
    fn finish(&mut self, part: &Part, buffer: &str) {
        if self.matched.is_some() {
            return;
        }
        if self.fallback.is_some() {
            if let Some(found) = part.regex.find(buffer) {
                self.matched = Some(found.end());
            }
            return;
        }
        if let Some(current) = self.sid
            && let Ok(sid) = part.dfa.next_eoi_state(&mut self.cache, current)
            && sid.is_match()
        {
            self.matched = Some(buffer.len());
        }
    }
}

fn floor(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil(text: &str, mut at: usize) -> usize {
    at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// The match of `regex` ending nearest `end` with some context around it.
fn excerpt(regex: &Regex, buffer: &str, end: usize) -> String {
    let stop = ceil(buffer, end.min(buffer.len()));
    let window = floor(buffer, stop.saturating_sub(EXCERPT_WINDOW));
    let found = regex.find_iter(&buffer[window..stop]).last().map(|m| (window + m.start(), window + m.end()));
    let (start, end) = found.unwrap_or((floor(buffer, stop.saturating_sub(EXCERPT_MATCH_MAX)), stop));
    excerpt_span(buffer, start, end)
}

pub(crate) fn excerpt_span(buffer: &str, start: usize, end: usize) -> String {
    let end = ceil(buffer, end.min(start + EXCERPT_MATCH_MAX).max(start));
    let before = floor(buffer, start.saturating_sub(EXCERPT_CONTEXT));
    let after = ceil(buffer, end + EXCERPT_CONTEXT);
    let mut text = String::new();
    if before > 0 {
        text.push('…');
    }
    text.push_str(&buffer[before..after]);
    if after < buffer.len() {
        text.push('…');
    }
    text.trim().to_owned()
}

/// One guard's conditions along one stream.
struct Run {
    guard: usize,
    conditions: Vec<Vec<PartState>>,
}

/// One stream: a text or thinking block, or one section of a call.
struct Sub {
    stream: GuardStream,
    block: usize,
    tool: Option<String>,
    path: Option<PathBuf>,
    buffer: String,
    runs: Vec<Run>,
    /// Guards already matched (or started) on it.
    started: HashSet<usize>,
}

/// A block of the response.
struct BlockScan {
    args: Option<ArgStream>,
    sub: Sub,
}

/// The pattern guards of one request, matched as it streams.
pub(crate) struct StreamScan {
    guards: Arc<Vec<Arc<Compiled>>>,
    blocks: std::collections::HashMap<usize, BlockScan>,
    /// Guards that matched: each fires once per response.
    hit: HashSet<usize>,
    /// Extra hits found in the same delta or section close, drained in `finish`.
    pending: Vec<Hit>,
    pub errors: Vec<String>,
}

impl StreamScan {
    /// `guards`: the stream-matched guards in force for this request.
    pub fn new(guards: Arc<Vec<Arc<Compiled>>>) -> Self {
        Self { guards, blocks: Default::default(), hit: HashSet::new(), pending: Vec::new(), errors: Vec::new() }
    }

    pub fn guard(&self, index: usize) -> &Arc<Compiled> {
        &self.guards[index]
    }

    fn sub(&self, stream: GuardStream, block: usize, tool: Option<String>, path: Option<PathBuf>) -> Sub {
        let mut sub = Sub { stream, block, tool, path, buffer: String::new(), runs: Vec::new(), started: HashSet::new() };
        self.start_runs(&mut sub);
        sub
    }

    /// Start following the guards that read `sub` now (its file may have
    /// become known), catching them up on what it has.
    fn start_runs(&self, sub: &mut Sub) {
        for (index, compiled) in self.guards.iter().enumerate() {
            if self.hit.contains(&index) || sub.started.contains(&index) {
                continue;
            }
            let tool = sub.tool.as_deref();
            if sub.stream == GuardStream::Tool && sub.path.is_none() && compiled.waits_for_path(tool.unwrap_or("")) {
                continue;
            }
            if !compiled.admits(sub.stream, tool, sub.path.as_deref()) {
                continue;
            }
            sub.started.insert(index);
            if compiled.conditions.is_empty() {
                continue;
            }
            let conditions = compiled.conditions.iter().map(|condition| condition.parts.iter().map(PartState::new).collect()).collect();
            let mut run = Run { guard: index, conditions };
            if !sub.buffer.is_empty() {
                feed_run(&mut run, compiled, &sub.buffer, 0);
            }
            sub.runs.push(run);
        }
    }

    pub fn text(&mut self, block: usize, delta: &str, thinking: bool) -> Option<Hit> {
        if self.guards.is_empty() {
            return None;
        }
        let stream = if thinking { GuardStream::Thinking } else { GuardStream::Text };
        if !self.blocks.contains_key(&block) {
            let sub = self.sub(stream, block, None, None);
            self.blocks.insert(block, BlockScan { args: None, sub });
        }
        let mut scan = self.blocks.remove(&block).expect("inserted above");
        let hit = self.append(&mut scan.sub, delta);
        self.blocks.insert(block, scan);
        hit
    }

    pub fn tool_start(&mut self, block: usize, name: &str) {
        if self.guards.is_empty() {
            return;
        }
        let sub = self.sub(GuardStream::Tool, block, Some(name.to_owned()), None);
        self.blocks.insert(block, BlockScan { args: Some(ArgStream::new(name)), sub });
    }

    pub fn tool_delta(&mut self, block: usize, partial_json: &str) -> Option<Hit> {
        let mut scan = self.blocks.remove(&block)?;
        let mut events = Vec::new();
        if let Some(args) = &mut scan.args {
            args.push(partial_json, &mut events);
        }
        let mut found = None;
        for event in events {
            let hits = match event {
                ArgEvent::Text(text) => self.append(&mut scan.sub, &text).into_iter().collect(),
                ArgEvent::Path(path) => {
                    if scan.sub.path.is_none() {
                        scan.sub.path = Some(path);
                        self.start_runs(&mut scan.sub);
                        self.check_runs(&mut scan.sub)
                    } else {
                        Vec::new()
                    }
                }
                ArgEvent::Section(path) => {
                    let hits = self.close(&mut scan.sub);
                    scan.sub = self.sub(GuardStream::Tool, block, scan.sub.tool.clone(), Some(path));
                    hits
                }
                ArgEvent::NewSection => {
                    let hits = self.close(&mut scan.sub);
                    scan.sub = self.sub(GuardStream::Tool, block, scan.sub.tool.clone(), None);
                    hits
                }
            };
            for hit in hits {
                if found.is_none() {
                    found = Some(hit);
                } else {
                    self.pending.push(hit);
                }
            }
        }
        self.blocks.insert(block, scan);
        found
    }

    /// The response ended: every open stream's end, and the ast conditions
    /// of the calls' sections. All hits, in block order.
    pub fn finish(&mut self) -> Vec<Hit> {
        let mut blocks: Vec<usize> = self.blocks.keys().copied().collect();
        blocks.sort_unstable();
        let mut hits = std::mem::take(&mut self.pending);
        for block in blocks {
            let mut scan = self.blocks.remove(&block).expect("listed");
            hits.extend(self.close(&mut scan.sub));
        }
        hits
    }

    fn append(&mut self, sub: &mut Sub, delta: &str) -> Option<Hit> {
        let from = sub.buffer.len();
        sub.buffer.push_str(delta);
        // Every run reads every byte; the first match is reported (others
        // stay matched and are reported on the next call).
        let mut first = None;
        for run in &mut sub.runs {
            if self.hit.contains(&run.guard) {
                continue;
            }
            let compiled = &self.guards[run.guard];
            if let Some(end) = feed_run(run, compiled, &sub.buffer, from)
                && first.is_none()
            {
                first = Some((run.guard, end));
            }
        }
        let (guard, end) = first?;
        Some(self.hit_at(sub, guard, end))
    }

    /// Hits already recorded in runs (a catch-up just matched).
    fn check_runs(&mut self, sub: &mut Sub) -> Vec<Hit> {
        let matched: Vec<(usize, usize)> = sub
            .runs
            .iter()
            .filter(|run| !self.hit.contains(&run.guard))
            .filter_map(|run| run_end(run).map(|end| (run.guard, end)))
            .collect();
        matched.into_iter().map(|(guard, end)| self.hit_at(sub, guard, end)).collect()
    }

    fn hit_at(&mut self, sub: &Sub, guard: usize, end: usize) -> Hit {
        self.hit.insert(guard);
        let compiled = &self.guards[guard];
        let regex = compiled.conditions.iter().flat_map(|condition| condition.parts.last()).map(|part| &part.regex).next();
        let excerpt = match regex {
            Some(regex) => excerpt(regex, &sub.buffer, end),
            None => excerpt_span(&sub.buffer, end.saturating_sub(EXCERPT_MATCH_MAX), end),
        };
        Hit { guard, stream: sub.stream, block: sub.block, excerpt, tool: sub.tool.clone(), path: sub.path.clone() }
    }

    /// A stream's end: the end-of-input transitions, then ast conditions.
    fn close(&mut self, sub: &mut Sub) -> Vec<Hit> {
        let mut matched = Vec::new();
        for run in &mut sub.runs {
            if self.hit.contains(&run.guard) {
                continue;
            }
            let compiled = &self.guards[run.guard];
            for (condition, states) in compiled.conditions.iter().zip(&mut run.conditions) {
                for (part, state) in condition.parts.iter().zip(states.iter_mut()) {
                    state.finish(part, &sub.buffer);
                }
            }
            if let Some(end) = run_end(run) {
                matched.push((run.guard, end));
            }
        }
        let mut hits: Vec<Hit> = matched.into_iter().map(|(guard, end)| self.hit_at(sub, guard, end)).collect();
        // ast-grep: what an edit or write introduced, in its file's language.
        if sub.stream != GuardStream::Tool || !matches!(sub.tool.as_deref(), Some("edit" | "write")) {
            return hits;
        }
        let Some(lang) = sub.path.as_deref().and_then(ast::Lang::of) else {
            return hits;
        };
        for index in 0..self.guards.len() {
            let compiled = self.guards[index].clone();
            if compiled.guard.ast_condition.is_empty() || self.hit.contains(&index) || !sub.started.contains(&index) {
                continue;
            }
            if let Some((_, range)) = ast::find(&compiled.guard.ast_condition, &sub.buffer, lang, &mut self.errors) {
                self.hit.insert(index);
                hits.push(Hit {
                    guard: index,
                    stream: GuardStream::Tool,
                    block: sub.block,
                    excerpt: excerpt_span(&sub.buffer, range.start, range.end),
                    tool: sub.tool.clone(),
                    path: sub.path.clone(),
                });
            }
        }
        hits
    }
}

/// Feed a run `buffer[from..]`; the end offset once one condition (all its
/// parts) matched.
fn feed_run(run: &mut Run, compiled: &Compiled, buffer: &str, from: usize) -> Option<usize> {
    for (condition, states) in compiled.conditions.iter().zip(&mut run.conditions) {
        for (part, state) in condition.parts.iter().zip(states.iter_mut()) {
            state.feed(part, buffer, from);
        }
    }
    run_end(run)
}

fn run_end(run: &Run) -> Option<usize> {
    run.conditions
        .iter()
        .filter_map(|states| states.iter().map(|state| state.matched).collect::<Option<Vec<usize>>>())
        .map(|ends| ends.into_iter().max().unwrap_or(0))
        .min()
}

/// [`super::test`].
pub(crate) fn test(guard: &Guard, sample: &Sample) -> TestOutcome {
    let mut outcome = TestOutcome::default();
    let compiled = match Compiled::new(guard.clone()) {
        Ok(compiled) => compiled,
        Err(error) => {
            outcome.errors.push(error);
            return outcome;
        }
    };
    let who =
        Who { model: sample.model.clone().unwrap_or_default(), roles: sample.role.iter().cloned().collect(), node: sample.node.clone() };
    let gate = if sample.model.is_none() && compiled.models.is_some() { Ok(()) } else { compiled.applies_to(&who) };
    if let Err(why) = gate {
        outcome.not_applicable = Some(why);
        return outcome;
    }
    if !compiled.streams() {
        outcome.not_applicable = Some("a behaviour guard: it watches what the agent does, not what it writes".into());
        return outcome;
    }
    let stream = sample.stream.unwrap_or(if sample.tool.is_some() { GuardStream::Tool } else { GuardStream::Text });
    let tool = sample.tool.as_deref().map(str::to_ascii_lowercase);
    if !compiled.admits(stream, tool.as_deref(), sample.path.as_deref()) {
        outcome.not_applicable = Some(match (stream, &compiled.globs) {
            (GuardStream::Tool, Some(_)) | (GuardStream::Tool, None)
                if sample.path.is_none() && compiled.waits_for_path(tool.as_deref().unwrap_or("")) =>
            {
                "it reads only calls on matching files: give the sample a path".into()
            }
            _ => "out of its scope".into(),
        });
        return outcome;
    }
    let text = &sample.text;
    for condition in &compiled.conditions {
        let found: Option<Vec<(usize, usize)>> =
            condition.parts.iter().map(|part| part.regex.find(text).map(|found| (found.start(), found.end()))).collect();
        if let Some(spans) = found {
            let (start, end) = spans.iter().fold((usize::MAX, 0), |(s, e), (a, b)| (s.min(*a), e.max(*b)));
            outcome.matches.push(TestMatch {
                condition: condition.source.clone(),
                span: start..end,
                excerpt: excerpt_span(text, start, end),
            });
        }
    }
    if stream == GuardStream::Tool
        && let Some(lang) = sample.path.as_deref().and_then(ast::Lang::of)
    {
        for pattern in &guard.ast_condition {
            if let Some((_, range)) = ast::find(std::slice::from_ref(pattern), text, lang, &mut outcome.errors) {
                outcome.matches.push(TestMatch {
                    condition: pattern.clone(),
                    excerpt: excerpt_span(text, range.start, range.end),
                    span: range,
                });
            }
        }
    }
    outcome
}
