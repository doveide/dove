//! DeepSeek tool calls written as text.
//!
//! DeepSeek models sometimes write a tool call into `content` instead of
//! `tool_calls`: the V4 `<｜DSML｜tool_calls>` envelope, or the V3 chat
//! template's tokens (`<｜tool▁calls▁begin｜>` …), often re-spelled (`_` for
//! `▁`, a dropped bar). [`DsmlHealing`] turns a well-formed one back into a
//! structured call as it streams, drops template control tokens and stray
//! closers, and lifts `<think>` blocks into reasoning. What it cannot heal is
//! left visible, and [`remove_dsml_leak`] strips it from the finished message
//! before it is kept: replaying that markup teaches the model to keep writing
//! calls as text. The agent then tells the model the call failed.
//!
//! No generic thinking healer runs (for every model's leaked `<thinking>`
//! fences). Arguments that don't parse reach the agent as text, which
//! repairs them against the tool's schema (dove-agent
//! `agent_loop/arguments.rs`) or reports where they break.

use std::{collections::HashMap, sync::LazyLock};

use regex::Regex;
use serde_json::{Map, Value as Json};

use crate::types::{Api, AssistantMessage, Content, Model};

const TOOL_CALLS_BEGIN: &str = "<｜tool▁calls▁begin｜>";
const TOOL_CALLS_END: &str = "<｜tool▁calls▁end｜>";
const TOOL_CALL_BEGIN: &str = "<｜tool▁call▁begin｜>";
const TOOL_CALL_END: &str = "<｜tool▁call▁end｜>";
const TOOL_SEPARATOR: &str = "<｜tool▁sep｜>";

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";
const LEGACY_TOOL_TYPE: &str = "function";
const LEGACY_JSON_FENCE: &str = "```json";
const CODE_FENCE: &str = "```";

const DSML_TOOL_CALLS_OPEN_FULLWIDTH: &str = "<｜DSML｜tool_calls>";
const DSML_TOOL_CALLS_CLOSE_FULLWIDTH: &str = "</｜DSML｜tool_calls>";
const DSML_TOOL_CALLS_OPEN_ASCII: &str = "<|DSML|tool_calls>";
const DSML_TOOL_CALLS_CLOSE_ASCII: &str = "</|DSML|tool_calls>";
const DSML_INVOKE_CLOSE_FULLWIDTH: &str = "</｜DSML｜invoke>";
const DSML_INVOKE_CLOSE_ASCII: &str = "</|DSML|invoke>";
const DSML_PARAMETER_CLOSE_FULLWIDTH: &str = "</｜DSML｜parameter>";
const DSML_PARAMETER_CLOSE_ASCII: &str = "</|DSML|parameter>";

const CONTROL_TOKENS: [&str; 15] = [
    "<｜begin▁of▁sentence｜>",
    "<｜end▁of▁sentence｜>",
    "<｜▁pad▁｜>",
    "<｜User｜>",
    "<｜Assistant｜>",
    "<|EOT|>",
    "<｜search▁begin｜>",
    "<｜search▁end｜>",
    "<｜fim▁hole｜>",
    "<｜fim▁begin｜>",
    "<｜fim▁end｜>",
    "<｜tool▁outputs▁begin｜>",
    "<｜tool▁outputs▁end｜>",
    "<｜tool▁output▁begin｜>",
    "<｜tool▁output▁end｜>",
];

/// Bare DSML closers with no open: leaked once a session's history is
/// poisoned; dropped from visible text.
const DSML_ORPHAN_CLOSE_TOKENS: [&str; 4] =
    [DSML_INVOKE_CLOSE_FULLWIDTH, DSML_INVOKE_CLOSE_ASCII, DSML_PARAMETER_CLOSE_FULLWIDTH, DSML_PARAMETER_CLOSE_ASCII];

static OUTSIDE_TOKENS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut tokens = vec![
        TOOL_CALLS_BEGIN,
        TOOL_CALLS_END,
        TOOL_CALL_BEGIN,
        THINK_OPEN,
        THINK_CLOSE,
        DSML_TOOL_CALLS_OPEN_FULLWIDTH,
        DSML_TOOL_CALLS_OPEN_ASCII,
        DSML_TOOL_CALLS_CLOSE_FULLWIDTH,
        DSML_TOOL_CALLS_CLOSE_ASCII,
    ];
    tokens.extend(DSML_ORPHAN_CLOSE_TOKENS);
    tokens.extend(CONTROL_TOKENS);
    tokens
});

/// Outside-state tokens dropped from visible text: closers with nothing
/// open, template control tokens.
static OUTSIDE_DROPPED_TOKENS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut tokens = vec![TOOL_CALLS_END, THINK_CLOSE, DSML_TOOL_CALLS_CLOSE_FULLWIDTH, DSML_TOOL_CALLS_CLOSE_ASCII];
    tokens.extend(CONTROL_TOKENS);
    tokens
});

/// DeepSeek template tokens as models and hosts re-spell them: `_` for the
/// tokenizer's `▁` (wholly or partly), or one fullwidth bar dropped. At least
/// one fullwidth bar is required: ASCII `<|…|>` tokens belong to other
/// templates (Kimi, Harmony), and a bare `<word>` is prose or XML.
static TEMPLATE_TOKEN_SPELLING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("<(｜?)([A-Za-z]+(?:[▁_][A-Za-z]+)*)(｜?)>").expect("spelling pattern"));
static TEMPLATE_TOKEN_SPELLING_AT_START: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^<(｜?)([A-Za-z]+(?:[▁_][A-Za-z]+)*)(｜?)>").expect("spelling pattern"));
/// A trailing fragment that may still grow into a template token.
static TEMPLATE_TOKEN_PARTIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new("^<｜?([A-Za-z▁_]*)(｜?)$").expect("partial pattern"));
static CANONICAL_TOKEN_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^<｜([A-Za-z]+(?:▁[A-Za-z]+)*)｜>$").expect("canonical pattern"));

/// Canonical template token by its spelling-independent key (`tool_calls_begin`).
static TEMPLATE_TOKEN_BY_KEY: LazyLock<HashMap<String, &'static str>> = LazyLock::new(|| {
    [TOOL_CALLS_BEGIN, TOOL_CALLS_END, TOOL_CALL_BEGIN, TOOL_CALL_END, TOOL_SEPARATOR]
        .into_iter()
        .chain(CONTROL_TOKENS)
        .filter_map(|token| {
            // `<｜▁pad▁｜>` and ASCII `<|EOT|>` fall outside the re-spelling grammar.
            let name = CANONICAL_TOKEN_NAME.captures(token)?.get(1)?.as_str().to_owned();
            Some((template_token_key(&name), token))
        })
        .collect()
});
/// `<`, both bars, the longest name, `>`.
static TEMPLATE_TOKEN_MAX_SPELLING: LazyLock<usize> =
    LazyLock::new(|| TEMPLATE_TOKEN_BY_KEY.keys().map(|key| key.chars().count()).max().unwrap_or(0) + 4);

const OUTSIDE_TEMPLATE_TOKENS: [&str; 18] = [
    TOOL_CALLS_BEGIN,
    TOOL_CALLS_END,
    TOOL_CALL_BEGIN,
    CONTROL_TOKENS[0],
    CONTROL_TOKENS[1],
    CONTROL_TOKENS[2],
    CONTROL_TOKENS[3],
    CONTROL_TOKENS[4],
    CONTROL_TOKENS[5],
    CONTROL_TOKENS[6],
    CONTROL_TOKENS[7],
    CONTROL_TOKENS[8],
    CONTROL_TOKENS[9],
    CONTROL_TOKENS[10],
    CONTROL_TOKENS[11],
    CONTROL_TOKENS[12],
    CONTROL_TOKENS[13],
    CONTROL_TOKENS[14],
];
const SEPARATOR_TOKENS: [&str; 1] = [TOOL_SEPARATOR];
/// A call's arguments end at its own close or, when the model skips that
/// close, at the section close or the next call's open (left for the next
/// state). Only the canonical close ends them unconditionally.
const ARGS_TERMINATOR_TOKENS: [&str; 3] = [TOOL_CALL_END, TOOL_CALLS_END, TOOL_CALL_BEGIN];
/// DeepSeek template tokens that structure a tool call.
const TOOL_CALL_TOKENS: [&str; 5] = [TOOL_CALLS_BEGIN, TOOL_CALLS_END, TOOL_CALL_BEGIN, TOOL_CALL_END, TOOL_SEPARATOR];

const DSML_SECTION_TOKENS: [&str; 4] = [DSML_TOOL_CALLS_CLOSE_FULLWIDTH, DSML_TOOL_CALLS_CLOSE_ASCII, "<｜DSML｜invoke", "<|DSML|invoke"];
const DSML_INVOKE_TOKENS: [&str; 4] = [DSML_INVOKE_CLOSE_FULLWIDTH, DSML_INVOKE_CLOSE_ASCII, "<｜DSML｜parameter", "<|DSML|parameter"];
const DSML_PARAMETER_CLOSE_TOKENS: [&str; 2] = [DSML_PARAMETER_CLOSE_FULLWIDTH, DSML_PARAMETER_CLOSE_ASCII];

/// A DSML invoke/parameter opener in visible text: a call whose `tool_calls`
/// wrapper is missing.
static BARE_DSML_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[｜|]DSML[｜|](?:invoke|parameter)\b").expect("bare open pattern"));
const VISIBLE_TAIL_LIMIT: usize = 48;

static DSML_NAME_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\sname="([^"]*)""#).expect("name pattern"));
static DSML_STRING_ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\sstring="(true|false)""#).expect("string pattern"));

fn template_token_key(name: &str) -> String {
    name.replace('▁', "_")
}

/// A token found in text: its canonical spelling and what was written.
#[derive(Clone, Debug)]
struct TokenMatch {
    token: &'static str,
    raw: String,
    index: usize,
}

fn resolve_spelling(captures: &regex::Captures<'_>) -> Option<&'static str> {
    if captures[1].is_empty() && captures[3].is_empty() {
        return None;
    }
    TEMPLATE_TOKEN_BY_KEY.get(&template_token_key(&captures[2])).copied()
}

/// The earliest of `tokens` in `text` at or after `from`, in its canonical
/// spelling or any accepted re-spelling.
fn find_template_token(text: &str, tokens: &[&'static str], from: usize) -> Option<TokenMatch> {
    TEMPLATE_TOKEN_SPELLING.captures_iter(&text[from..]).find_map(|captures| {
        let token = resolve_spelling(&captures).filter(|token| tokens.contains(token))?;
        let whole = captures.get(0)?;
        Some(TokenMatch { token, raw: whole.as_str().to_owned(), index: from + whole.start() })
    })
}

fn template_token_at_start(text: &str) -> Option<TokenMatch> {
    let captures = TEMPLATE_TOKEN_SPELLING_AT_START.captures(text)?;
    let token = resolve_spelling(&captures)?;
    Some(TokenMatch { token, raw: captures[0].to_owned(), index: 0 })
}

/// Bytes of a trailing fragment of `text` that could still complete into a
/// template token spelling.
fn template_token_partial_length(text: &str) -> usize {
    let Some(start) = text.rfind('<') else { return 0 };
    let tail = &text[start..];
    if tail.chars().count() >= *TEMPLATE_TOKEN_MAX_SPELLING {
        return 0;
    }
    let Some(captures) = TEMPLATE_TOKEN_PARTIAL.captures(tail) else { return 0 };
    let key = template_token_key(&captures[1]);
    let viable = if captures[2].is_empty() {
        TEMPLATE_TOKEN_BY_KEY.keys().any(|known| known.starts_with(&key))
    } else {
        TEMPLATE_TOKEN_BY_KEY.contains_key(&key)
    };
    if viable { tail.len() } else { 0 }
}

/// Bytes of the longest proper prefix of `tag` that `text` ends with.
fn partial_suffix_overlap(text: &str, tag: &str) -> usize {
    let mut cuts: Vec<usize> = tag.char_indices().map(|(at, _)| at).skip(1).collect();
    cuts.reverse();
    cuts.into_iter().find(|&cut| text.ends_with(&tag[..cut])).unwrap_or(0)
}

fn partial_suffix_overlap_any(text: &str, tags: &[&str]) -> usize {
    tags.iter().map(|tag| partial_suffix_overlap(text, tag)).max().unwrap_or(0)
}

/// The earliest of `tokens` in `text`; at one position the longest wins.
fn find_earliest_token(text: &str, tokens: &[&'static str]) -> Option<(usize, &'static str)> {
    let mut best: Option<(usize, &'static str)> = None;
    for token in tokens {
        if let Some(index) = text.find(token) {
            best = match best {
                Some((at, known)) if at < index || (at == index && known.len() >= token.len()) => Some((at, known)),
                _ => Some((index, token)),
            };
        }
    }
    best
}

/// Markdown code the model has written in visible text, so re-spelled
/// tokens it quotes stay prose. `fence`: the backtick run that opened the
/// current span or block (0 outside code); `run`: a run still being read;
/// `newline`: the last non-blank character was a line break.
#[derive(Clone, Copy, Default)]
struct CodeState {
    fence: usize,
    run: usize,
    newline: bool,
}

/// A finished backtick run opens code, or closes it when it matches.
fn settle_backtick_run(fence: usize, run: usize) -> usize {
    if run == 0 {
        fence
    } else if fence == 0 {
        run
    } else if run == fence {
        0
    } else {
        fence
    }
}

fn advance_code_state(state: CodeState, text: &str) -> CodeState {
    let CodeState { mut fence, mut run, mut newline } = state;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            newline = false;
            continue;
        }
        fence = settle_backtick_run(fence, run);
        run = 0;
        if ch == '\n' {
            // A blank line ends the paragraph and any inline span left open in it.
            if newline && fence < 3 {
                fence = 0;
            }
            newline = true;
        } else if !ch.is_whitespace() {
            newline = false;
        }
    }
    CodeState { fence, run, newline }
}

/// Whether an inline span opened by a `fence`-long run closes in `text`
/// before its paragraph ends; `None` until the stream decides.
fn inline_span_closes(text: &str, fence: usize, last: bool) -> Option<bool> {
    let (mut run, mut newline) = (0, false);
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            newline = false;
            continue;
        }
        if run == fence {
            return Some(true);
        }
        run = 0;
        if ch == '\n' {
            if newline {
                return Some(false);
            }
            newline = true;
        } else if !ch.is_whitespace() {
            newline = false;
        }
    }
    last.then_some(run == fence)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Outside,
    Thinking,
    Section,
    Header,
    Args,
    LegacyName,
    LegacyArgs,
    DsmlSection,
    DsmlInvoke,
    DsmlParam,
}

#[derive(Debug, PartialEq)]
enum ScanEvent {
    Text(String),
    Thinking(String),
    Tool { name: String, arguments: Json },
}

enum OutsideToken {
    Token(TokenMatch),
    /// A token after an unclosed inline run: hold from here until the paragraph decides.
    Hold(usize),
}

/// The in-band scanner: visible text in, text, reasoning and complete tool
/// calls out.
#[derive(Default)]
struct Scanner {
    buffer: String,
    state: Option<State>,
    in_tool_section: bool,
    name: String,
    dsml_args: Map<String, Json>,
    dsml_param_name: String,
    dsml_param_is_string: bool,
    dsml_param_raw: String,
    /// Unclassified wrapper text, kept until an invoke proves it a tool call.
    pending_dsml_section: Option<String>,
    strip_leading_whitespace: bool,
    /// Visible text carries a bare DSML opener (a call missing its wrapper):
    /// its closers stay, so leak recovery finds where the broken call ends.
    bare_dsml_open_visible: bool,
    visible_tail: String,
    code: CodeState,
}

impl Scanner {
    fn state(&self) -> State {
        self.state.unwrap_or(State::Outside)
    }

    fn feed(&mut self, text: &str) -> Vec<ScanEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        self.buffer.push_str(text);
        self.consume(false)
    }

    fn flush(&mut self) -> Vec<ScanEvent> {
        self.consume(true)
    }

    fn consume(&mut self, last: bool) -> Vec<ScanEvent> {
        let mut events = Vec::new();
        while !self.buffer.is_empty() {
            let progressed = match self.state() {
                State::Outside => {
                    self.consume_outside(last, &mut events);
                    self.state() != State::Outside
                }
                State::Thinking => {
                    self.consume_thinking(last, &mut events);
                    last || self.state() != State::Thinking
                }
                State::Section => self.consume_section(last, &mut events),
                State::Header => self.consume_header(last),
                State::LegacyName => self.consume_legacy_name(last),
                State::Args | State::LegacyArgs => self.consume_args(last, &mut events),
                State::DsmlSection => self.consume_dsml_section(last, &mut events),
                State::DsmlInvoke => self.consume_dsml_invoke(last, &mut events),
                State::DsmlParam => self.consume_dsml_param(last),
            };
            if !progressed {
                break;
            }
        }
        if last && self.state() == State::Thinking {
            self.state = Some(State::Outside);
        }
        if last && let Some(pending) = self.pending_dsml_section.take() {
            let rest = std::mem::take(&mut self.buffer);
            self.emit_text(&format!("{pending}{rest}"), &mut events);
            self.state = Some(State::Outside);
        }
        events
    }

    fn consume_outside(&mut self, last: bool, events: &mut Vec<ScanEvent>) {
        while !self.buffer.is_empty() {
            if self.strip_leading_whitespace {
                // Template whitespace after a dropped control token never shows.
                let trimmed = self.buffer.trim_start().len();
                if trimmed == 0 {
                    self.buffer.clear();
                    return;
                }
                self.buffer.drain(..self.buffer.len() - trimmed);
                self.strip_leading_whitespace = false;
            }
            let found = self.find_outside_token(last);
            let found = match found {
                Some(OutsideToken::Hold(index)) => {
                    let text: String = self.buffer.drain(..index).collect();
                    self.emit_text(&text, events);
                    return;
                }
                Some(OutsideToken::Token(found)) => found,
                None => {
                    let hold = if last {
                        0
                    } else {
                        partial_suffix_overlap_any(&self.buffer, &OUTSIDE_TOKENS).max(template_token_partial_length(&self.buffer))
                    };
                    let text: String = self.buffer.drain(..self.buffer.len() - hold).collect();
                    self.emit_text(&text, events);
                    return;
                }
            };
            let text: String = self.buffer.drain(..found.index).collect();
            self.emit_text(&text, events);
            self.buffer.drain(..found.raw.len());
            // Markup inside an open inline span proves its backticks never closed.
            if found.raw != found.token {
                let fence = settle_backtick_run(self.code.fence, self.code.run);
                if fence > 0 && fence < 3 {
                    self.code = CodeState::default();
                }
            }
            let token = found.token;
            if token == TOOL_CALLS_BEGIN {
                self.in_tool_section = true;
                self.state = Some(State::Section);
                return;
            }
            if token == TOOL_CALL_BEGIN {
                self.in_tool_section = false;
                self.state = Some(State::Header);
                return;
            }
            if token == THINK_OPEN {
                self.state = Some(State::Thinking);
                return;
            }
            if token == DSML_TOOL_CALLS_OPEN_FULLWIDTH || token == DSML_TOOL_CALLS_OPEN_ASCII {
                self.pending_dsml_section = Some(found.raw);
                self.state = Some(State::DsmlSection);
                return;
            }
            if DSML_ORPHAN_CLOSE_TOKENS.contains(&token) {
                if self.bare_dsml_open_visible {
                    self.emit_text(&found.raw, events);
                }
                continue;
            }
            if self.bare_dsml_open_visible && (token == DSML_TOOL_CALLS_CLOSE_FULLWIDTH || token == DSML_TOOL_CALLS_CLOSE_ASCII) {
                // Closes the malformed call: kept as its end marker.
                self.emit_text(&found.raw, events);
                self.bare_dsml_open_visible = false;
                continue;
            }
            if OUTSIDE_DROPPED_TOKENS.contains(&token) {
                self.strip_leading_whitespace = true;
            }
        }
    }

    fn emit_text(&mut self, text: &str, events: &mut Vec<ScanEvent>) {
        if text.is_empty() {
            return;
        }
        events.push(ScanEvent::Text(text.to_owned()));
        self.visible_tail.push_str(text);
        let excess = self.visible_tail.chars().count().saturating_sub(VISIBLE_TAIL_LIMIT);
        if excess > 0 {
            let cut = self.visible_tail.char_indices().nth(excess).map_or(self.visible_tail.len(), |(at, _)| at);
            self.visible_tail.drain(..cut);
        }
        self.code = advance_code_state(self.code, text);
        if !self.bare_dsml_open_visible && BARE_DSML_OPEN.is_match(&self.visible_tail) {
            self.bare_dsml_open_visible = true;
        }
    }

    fn consume_thinking(&mut self, last: bool, events: &mut Vec<ScanEvent>) {
        match self.buffer.find(THINK_CLOSE) {
            None => {
                let hold = if last { 0 } else { partial_suffix_overlap(&self.buffer, THINK_CLOSE) };
                let thinking: String = self.buffer.drain(..self.buffer.len() - hold).collect();
                emit_thinking(thinking, events);
                if last {
                    self.state = Some(State::Outside);
                }
            }
            Some(close) => {
                let thinking: String = self.buffer.drain(..close).collect();
                emit_thinking(thinking, events);
                self.buffer.drain(..THINK_CLOSE.len());
                self.state = Some(State::Outside);
            }
        }
    }

    fn consume_section(&mut self, last: bool, events: &mut Vec<ScanEvent>) -> bool {
        while !self.buffer.is_empty() {
            // Whitespace before a token is template layout and goes with it;
            // before prose it belongs to the prose.
            let indent = self.buffer.len() - self.buffer.trim_start().len();
            let rest = &self.buffer[indent..];
            let lead = template_token_at_start(rest);
            if let Some(lead) = &lead {
                let token = lead.token;
                let skip = indent + lead.raw.len();
                self.buffer.drain(..skip);
                if token == TOOL_CALLS_END {
                    self.in_tool_section = false;
                    self.state = Some(State::Outside);
                    return true;
                }
                if token == TOOL_CALL_BEGIN {
                    self.state = Some(State::Header);
                    return true;
                }
                // Any other template token here is structure, never prose.
                continue;
            }
            if rest.is_empty() || template_token_partial_length(rest) == rest.len() {
                if !last {
                    return false;
                }
                // The stream ended on layout whitespace or mid-token.
                self.buffer.clear();
                return true;
            }
            // Prose after a stray section open stays visible; trailing
            // whitespace waits until what follows decides.
            let first = rest.chars().next().map_or(0, char::len_utf8);
            let next = rest[first..].find('<').map(|at| at + first);
            let run_end = next.map_or(self.buffer.len(), |at| indent + at);
            let prose = self.buffer[..run_end].trim_end().to_owned();
            self.buffer.drain(..prose.len());
            self.emit_text(&prose, events);
        }
        last
    }

    fn consume_header(&mut self, last: bool) -> bool {
        let Some(separator) = find_template_token(&self.buffer, &SEPARATOR_TOKENS, 0) else {
            if last {
                self.reset_tool(State::Outside);
            }
            return false;
        };
        let head = self.buffer[..separator.index].trim().to_owned();
        self.buffer.drain(..separator.index + separator.raw.len());
        if head == LEGACY_TOOL_TYPE {
            self.state = Some(State::LegacyName);
            return true;
        }
        self.name = head;
        self.state = Some(State::Args);
        true
    }

    fn consume_legacy_name(&mut self, last: bool) -> bool {
        let Some(fence) = self.buffer.find(LEGACY_JSON_FENCE) else {
            if last {
                self.reset_tool(State::Outside);
            }
            return false;
        };
        self.name = self.buffer[..fence].trim().to_owned();
        self.buffer.drain(..fence + LEGACY_JSON_FENCE.len());
        if self.buffer.starts_with("\r\n") {
            self.buffer.drain(..2);
        } else if self.buffer.starts_with('\n') {
            self.buffer.drain(..1);
        }
        self.state = Some(State::LegacyArgs);
        true
    }

    fn consume_args(&mut self, last: bool, events: &mut Vec<ScanEvent>) -> bool {
        let mut from = 0;
        let mut end = None;
        let mut raw_args = String::new();
        while let Some(candidate) = find_template_token(&self.buffer, &ARGS_TERMINATOR_TOKENS, from) {
            raw_args = self.buffer[..candidate.index].to_owned();
            if self.state() == State::LegacyArgs
                && let Some(fence) = raw_args.rfind(CODE_FENCE)
            {
                raw_args.truncate(fence);
            }
            // The call's own close in its canonical spelling always ends it. A
            // re-spelled close and the fallbacks end it only once the arguments
            // before them are no longer an open JSON prefix (a grep for the
            // token, a write of this very file).
            let trimmed = raw_args.trim();
            if candidate.raw == TOOL_CALL_END || trimmed.is_empty() || classify_json_prefix(trimmed) != JsonPrefix::Prefix {
                end = Some(candidate);
                break;
            }
            from = candidate.index + candidate.raw.len();
        }
        let Some(end) = end else {
            if last {
                self.reset_tool(State::Outside);
            }
            return false;
        };
        // Only the call's own close belongs to it; a section close or the
        // next call's open stays for the state that owns it.
        let consumed = end.index + if end.token == TOOL_CALL_END { end.raw.len() } else { 0 };
        events.push(ScanEvent::Tool { name: std::mem::take(&mut self.name), arguments: parse_arguments(&raw_args) });
        self.buffer.drain(..consumed);
        self.reset_tool(if self.in_tool_section { State::Section } else { State::Outside });
        true
    }

    fn consume_dsml_section(&mut self, last: bool, events: &mut Vec<ScanEvent>) -> bool {
        let initial = self.buffer.clone();
        let consumed = |scanner: &Self| initial[..initial.len() - scanner.buffer.len()].to_owned();
        while !self.buffer.is_empty() {
            self.skip_whitespace();
            if let Some(close) = self.matching_close(DSML_TOOL_CALLS_CLOSE_FULLWIDTH, DSML_TOOL_CALLS_CLOSE_ASCII) {
                if let Some(pending) = self.pending_dsml_section.take() {
                    // A wrapper without an invoke stays visible for leak recovery.
                    let text = format!("{pending}{}{close}", consumed(self));
                    self.emit_text(&text, events);
                }
                self.buffer.drain(..close.len());
                self.state = Some(State::Outside);
                return true;
            }
            if let Some((name, _)) = self.match_dsml_open("invoke") {
                self.pending_dsml_section = None;
                self.name = name;
                self.dsml_args = Map::new();
                self.state = Some(State::DsmlInvoke);
                return true;
            }
            if !last {
                if (self.buffer.starts_with("<｜DSML｜invoke") || self.buffer.starts_with("<|DSML|invoke")) && !self.buffer.contains('>')
                {
                    break;
                }
                if partial_suffix_overlap_any(&self.buffer, &DSML_SECTION_TOKENS) == self.buffer.len() {
                    break;
                }
            }
            if self.buffer.is_empty() {
                break;
            }
            self.drop_first_char();
        }
        if self.pending_dsml_section.is_some() {
            let more = consumed(self);
            if let Some(pending) = &mut self.pending_dsml_section {
                pending.push_str(&more);
            }
        }
        last
    }

    fn consume_dsml_invoke(&mut self, last: bool, events: &mut Vec<ScanEvent>) -> bool {
        while !self.buffer.is_empty() {
            self.skip_whitespace();
            if let Some(close) = self.matching_close(DSML_INVOKE_CLOSE_FULLWIDTH, DSML_INVOKE_CLOSE_ASCII) {
                self.buffer.drain(..close.len());
                let arguments = Json::Object(std::mem::take(&mut self.dsml_args));
                events.push(ScanEvent::Tool { name: std::mem::take(&mut self.name), arguments });
                self.reset_dsml_tool();
                self.state = Some(State::DsmlSection);
                return true;
            }
            if let Some((name, string)) = self.match_dsml_open("parameter") {
                self.dsml_param_name = name;
                self.dsml_param_is_string = string.as_deref() != Some("false");
                self.state = Some(State::DsmlParam);
                return true;
            }
            if !last {
                if (self.buffer.starts_with("<｜DSML｜parameter") || self.buffer.starts_with("<|DSML|parameter"))
                    && !self.buffer.contains('>')
                {
                    return false;
                }
                if partial_suffix_overlap_any(&self.buffer, &DSML_INVOKE_TOKENS) == self.buffer.len() {
                    return false;
                }
            }
            self.drop_first_char();
        }
        last
    }

    fn consume_dsml_param(&mut self, last: bool) -> bool {
        let Some((index, close)) = find_earliest_token(&self.buffer, &DSML_PARAMETER_CLOSE_TOKENS) else {
            let hold = if last { 0 } else { partial_suffix_overlap_any(&self.buffer, &DSML_PARAMETER_CLOSE_TOKENS) };
            let chunk: String = self.buffer.drain(..self.buffer.len() - hold).collect();
            self.dsml_param_raw.push_str(&chunk);
            if last {
                self.reset_dsml_tool();
            }
            return false;
        };
        let chunk: String = self.buffer.drain(..index).collect();
        self.dsml_param_raw.push_str(&chunk);
        let raw = std::mem::take(&mut self.dsml_param_raw);
        self.dsml_args.insert(std::mem::take(&mut self.dsml_param_name), coerce_dsml_value(raw, self.dsml_param_is_string));
        self.buffer.drain(..close.len());
        self.dsml_param_is_string = true;
        self.state = Some(State::DsmlInvoke);
        true
    }

    /// The earliest outside-state token: a literal or a re-spelled template
    /// token (ties keep the literal). A re-spelled token inside code the model
    /// quoted is prose about the token; after an unclosed inline run, its
    /// index is held from until the paragraph decides.
    fn find_outside_token(&self, last: bool) -> Option<OutsideToken> {
        let literal = find_earliest_token(&self.buffer, &OUTSIDE_TOKENS);
        let before_literal = |index: usize| literal.is_none_or(|(at, _)| index < at);
        let mut template = find_template_token(&self.buffer, &OUTSIDE_TEMPLATE_TOKENS, 0);
        while let Some(found) = &template
            && found.raw != found.token
            && before_literal(found.index)
        {
            let code = advance_code_state(self.code, &self.buffer[..found.index]);
            let fence = settle_backtick_run(code.fence, code.run);
            if fence == 0 {
                break;
            }
            if fence < 3 {
                match inline_span_closes(&self.buffer[found.index + found.raw.len()..], fence, last) {
                    None => return Some(OutsideToken::Hold(found.index)),
                    Some(false) => break,
                    Some(true) => {}
                }
            }
            template = find_template_token(&self.buffer, &OUTSIDE_TEMPLATE_TOKENS, found.index + found.raw.len());
        }
        if let Some(found) = template.filter(|found| before_literal(found.index)) {
            return Some(OutsideToken::Token(found));
        }
        literal.map(|(index, token)| OutsideToken::Token(TokenMatch { token, raw: token.to_owned(), index }))
    }

    fn matching_close(&self, fullwidth: &'static str, ascii: &'static str) -> Option<&'static str> {
        [fullwidth, ascii].into_iter().find(|close| self.buffer.starts_with(close))
    }

    /// A complete `<｜DSML｜{kind} name="…" …>` tag at the buffer's start,
    /// consumed: its name and `string` attribute.
    fn match_dsml_open(&mut self, kind: &str) -> Option<(String, Option<String>)> {
        if !self.buffer.starts_with(&format!("<｜DSML｜{kind}")) && !self.buffer.starts_with(&format!("<|DSML|{kind}")) {
            return None;
        }
        let end = self.buffer.find('>')?;
        let tag = &self.buffer[..=end];
        let name = DSML_NAME_ATTR.captures(tag)?[1].to_owned();
        let string = DSML_STRING_ATTR.captures(tag).map(|captures| captures[1].to_owned());
        self.buffer.drain(..=end);
        Some((name, string))
    }

    fn skip_whitespace(&mut self) {
        let skipped = self.buffer.len() - self.buffer.trim_start().len();
        self.buffer.drain(..skipped);
    }

    fn drop_first_char(&mut self) {
        let width = self.buffer.chars().next().map_or(0, char::len_utf8);
        self.buffer.drain(..width);
    }

    fn reset_tool(&mut self, next: State) {
        self.state = Some(next);
        self.name.clear();
    }

    fn reset_dsml_tool(&mut self) {
        self.name.clear();
        self.dsml_args = Map::new();
        self.dsml_param_name.clear();
        self.dsml_param_is_string = true;
        self.dsml_param_raw.clear();
    }
}

fn emit_thinking(thinking: String, events: &mut Vec<ScanEvent>) {
    if !thinking.is_empty() {
        events.push(ScanEvent::Thinking(thinking));
    }
}

/// A legacy call's JSON arguments: an object as is, anything else that
/// parses as `{}`, text that doesn't parse as that text (the tool reports
/// it, dove's convention for malformed arguments).
fn parse_arguments(raw: &str) -> Json {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Json::Object(Map::new());
    }
    match serde_json::from_str::<Json>(trimmed) {
        Ok(Json::Object(map)) => Json::Object(map),
        Ok(_) => Json::Object(Map::new()),
        Err(_) => Json::String(trimmed.to_owned()),
    }
}

/// A DSML parameter: verbatim when `string="true"` (the default), else JSON
/// when it parses.
fn coerce_dsml_value(raw: String, is_string: bool) -> Json {
    if is_string {
        return Json::String(raw);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Json::String(raw);
    }
    serde_json::from_str(trimmed).unwrap_or(Json::String(raw))
}

#[derive(Debug, PartialEq, Eq)]
enum JsonPrefix {
    Complete,
    Prefix,
    Invalid,
}

/// `text` against strict JSON: one whole value, a prefix more bytes could
/// complete, or a dead end.
fn classify_json_prefix(text: &str) -> JsonPrefix {
    #[derive(Clone, Copy, PartialEq)]
    enum Expect {
        Value,
        KeyOrEnd,
        Key,
        Colon,
        CommaOrObjectEnd,
        ValueOrArrayEnd,
        CommaOrArrayEnd,
        End,
    }
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut stack: Vec<bool> = Vec::new(); // true: object
    let mut expect = Expect::Value;
    let after_value = |stack: &[bool]| match stack.last() {
        None => Expect::End,
        Some(true) => Expect::CommaOrObjectEnd,
        Some(false) => Expect::CommaOrArrayEnd,
    };
    // 1: done, 0: prefix, -1: invalid.
    let scan_string = |i: &mut usize| -> i8 {
        *i += 1;
        while *i < n {
            match bytes[*i] {
                b'"' => {
                    *i += 1;
                    return 1;
                }
                b'\\' => {
                    *i += 1;
                    if *i >= n {
                        return 0;
                    }
                    let escape = bytes[*i];
                    if !b"\"\\/bfnrtu".contains(&escape) {
                        return -1;
                    }
                    *i += 1;
                    if escape == b'u' {
                        for _ in 0..4 {
                            if *i >= n {
                                return 0;
                            }
                            if !bytes[*i].is_ascii_hexdigit() {
                                return -1;
                            }
                            *i += 1;
                        }
                    }
                }
                byte if byte < 0x20 => return -1,
                _ => *i += 1,
            }
        }
        0
    };
    let scan_number = |i: &mut usize| -> i8 {
        if bytes[*i] == b'-' {
            *i += 1;
        }
        if *i >= n {
            return 0;
        }
        if bytes[*i] == b'0' {
            *i += 1;
        } else if bytes[*i].is_ascii_digit() {
            while *i < n && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        } else {
            return -1;
        }
        if *i < n && bytes[*i] == b'.' {
            *i += 1;
            if *i >= n {
                return 0;
            }
            if !bytes[*i].is_ascii_digit() {
                return -1;
            }
            while *i < n && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        }
        if *i < n && (bytes[*i] == b'e' || bytes[*i] == b'E') {
            *i += 1;
            if *i < n && (bytes[*i] == b'+' || bytes[*i] == b'-') {
                *i += 1;
            }
            if *i >= n {
                return 0;
            }
            if !bytes[*i].is_ascii_digit() {
                return -1;
            }
            while *i < n && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        }
        1
    };
    while i < n {
        let c = bytes[i];
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
            continue;
        }
        match expect {
            Expect::End => return JsonPrefix::Invalid,
            Expect::Value | Expect::ValueOrArrayEnd => {
                if expect == Expect::ValueOrArrayEnd && c == b']' {
                    stack.pop();
                    i += 1;
                    expect = after_value(&stack);
                    continue;
                }
                match c {
                    b'{' => {
                        stack.push(true);
                        i += 1;
                        expect = Expect::KeyOrEnd;
                    }
                    b'[' => {
                        stack.push(false);
                        i += 1;
                        expect = Expect::ValueOrArrayEnd;
                    }
                    b'"' => match scan_string(&mut i) {
                        1 => expect = after_value(&stack),
                        0 => return JsonPrefix::Prefix,
                        _ => return JsonPrefix::Invalid,
                    },
                    b'-' | b'0'..=b'9' => match scan_number(&mut i) {
                        1 => expect = after_value(&stack),
                        0 => return JsonPrefix::Prefix,
                        _ => return JsonPrefix::Invalid,
                    },
                    b't' | b'f' | b'n' => {
                        let word: &[u8] = match c {
                            b't' => b"true",
                            b'f' => b"false",
                            _ => b"null",
                        };
                        let available = (n - i).min(word.len());
                        if bytes[i..i + available] != word[..available] {
                            return JsonPrefix::Invalid;
                        }
                        if available < word.len() {
                            return JsonPrefix::Prefix;
                        }
                        i += word.len();
                        expect = after_value(&stack);
                    }
                    _ => return JsonPrefix::Invalid,
                }
            }
            Expect::KeyOrEnd | Expect::Key => {
                if expect == Expect::KeyOrEnd && c == b'}' {
                    stack.pop();
                    i += 1;
                    expect = after_value(&stack);
                    continue;
                }
                if c != b'"' {
                    return JsonPrefix::Invalid;
                }
                match scan_string(&mut i) {
                    1 => expect = Expect::Colon,
                    0 => return JsonPrefix::Prefix,
                    _ => return JsonPrefix::Invalid,
                }
            }
            Expect::Colon => {
                if c != b':' {
                    return JsonPrefix::Invalid;
                }
                i += 1;
                expect = Expect::Value;
            }
            Expect::CommaOrObjectEnd => {
                i += 1;
                match c {
                    b',' => expect = Expect::Key,
                    b'}' => {
                        stack.pop();
                        expect = after_value(&stack);
                    }
                    _ => return JsonPrefix::Invalid,
                }
            }
            Expect::CommaOrArrayEnd => {
                i += 1;
                match c {
                    b',' => expect = Expect::Value,
                    b']' => {
                        stack.pop();
                        expect = after_value(&stack);
                    }
                    _ => return JsonPrefix::Invalid,
                }
            }
        }
    }
    if expect == Expect::End { JsonPrefix::Complete } else { JsonPrefix::Prefix }
}

/// What [`DsmlHealing`] makes of streamed visible text.
#[derive(Debug, PartialEq)]
pub(crate) enum Healed {
    Text(String),
    Thinking(String),
    ToolCall { id: String, name: String, arguments: String },
}

/// Stream markup healing with the `dsml` pattern: fed one channel
/// (`delta.content`), it yields cleaned text, reasoning, and the tool calls
/// it rebuilt, in stream order.
#[derive(Default)]
pub(crate) struct DsmlHealing {
    scanner: Scanner,
}

impl DsmlHealing {
    /// `structured`: the same chunk carries structured `tool_calls`, which
    /// stay the one source of calls (rebuilt ones are dropped).
    pub fn feed(&mut self, text: &str, structured: bool) -> Vec<Healed> {
        let events = self.scanner.feed(text);
        convert(events, structured)
    }

    /// The stream ended: held-back text, and nothing of a partial call.
    pub fn flush(&mut self) -> Vec<Healed> {
        let events = self.scanner.flush();
        convert(events, false)
    }
}

fn convert(events: Vec<ScanEvent>, drop_calls: bool) -> Vec<Healed> {
    events
        .into_iter()
        .filter_map(|event| match event {
            ScanEvent::Text(text) => Some(Healed::Text(text)),
            ScanEvent::Thinking(thinking) => Some(Healed::Thinking(thinking)),
            ScanEvent::Tool { .. } if drop_calls => None,
            ScanEvent::Tool { name, arguments } => {
                let id = format!("call_{:024x}", rand::random::<u128>() & ((1u128 << 96) - 1));
                Some(Healed::ToolCall { id, name, arguments: arguments.to_string() })
            }
        })
        .collect()
}

// ----- leak recovery -----------------------------------------------------------

/// Structural DSML tags in either bar spelling, doubled delimiters and the
/// malformed ` calls` wrapper included.
static DSML_TAG_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<\s*/?\s*[｜|]{1,2}\s*DSML\s*[｜|]{1,2}\s*(?:tool_calls|invoke|parameter|calls)\b[^<>]*>?").expect("tag pattern")
});
static CLOSING_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^<\s*/").expect("closing pattern"));
/// The identifier-only line a degraded model writes instead of `<｜DSML｜invoke name="…">`.
static TRAILING_TOOL_NAME_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|\n)[ \t]*[A-Za-z_][\w.-]*[ \t]*\r?\n[ \t]*$").expect("name line pattern"));
static BLANK_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\r?\n[ \t]*\r?\n").expect("blank line pattern"));

/// Whether leak recovery applies: a DeepSeek model (others never write
/// DeepSeek tool calls, so such markup from them is prose).
pub fn is_dsml_leak_target(model: &Model) -> bool {
    model.id.to_lowercase().contains("deepseek")
}

/// Code the model quoted (fences, inline spans): `(start, end)` byte ranges.
fn quoted_code_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("```") || rest.starts_with("~~~") {
            let fence = &rest[..3];
            let end = rest[3..].find(fence).map_or(text.len(), |at| i + 3 + at + 3);
            spans.push((i, end));
            i = end;
            continue;
        }
        if let Some(inner) = rest.strip_prefix('`')
            && let Some(stop) = inner.find(['`', '\n'])
            && inner[stop..].starts_with('`')
        {
            let end = i + 1 + stop + 1;
            spans.push((i, end));
            i = end;
            continue;
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
    spans
}

/// One stretch of unquoted text without its broken call: from the first
/// markup tag (or the tool-name line before it) through the last; when no
/// closer arrived, the dangling value runs to the next blank line.
fn strip_unquoted(text: &str) -> String {
    // (start, end, closing)
    let mut tags: Vec<(usize, usize, bool)> =
        DSML_TAG_PATTERN.find_iter(text).map(|found| (found.start(), found.end(), CLOSING_TAG.is_match(found.as_str()))).collect();
    let mut from = 0;
    while let Some(found) = find_template_token(text, &TOOL_CALL_TOKENS, from) {
        let end = found.index + found.raw.len();
        tags.push((found.index, end, found.token == TOOL_CALL_END || found.token == TOOL_CALLS_END));
        from = end;
    }
    if tags.is_empty() {
        return text.to_owned();
    }
    tags.sort_by_key(|tag| tag.0);
    let (first, last) = (tags[0], tags[tags.len() - 1]);
    let mut start = first.0;
    if let Some(captures) = TRAILING_TOOL_NAME_LINE.captures(&text[..start]) {
        start = captures.get(0).map_or(start, |m| m.start()) + captures[1].len();
    }
    let mut end = last.1;
    if !last.2 {
        end = BLANK_LINE.find(&text[last.1..]).map_or(text.len(), |blank| last.1 + blank.start());
    }
    let before = text[..start].trim_end();
    let after = text[end..].trim_start();
    if !before.is_empty() && !after.is_empty() { format!("{before}\n\n{after}") } else { format!("{before}{after}") }
}

/// `text` without leaked DeepSeek tool-call markup (DSML or template
/// tokens), quoted code left intact; `None` when there is none.
pub fn strip_dsml_tool_markup(text: &str) -> Option<String> {
    if !text.contains("DSML") && !text.contains('｜') {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in quoted_code_spans(text) {
        out.push_str(&strip_unquoted(&text[cursor..start]));
        out.push_str(&text[start..end]);
        cursor = end;
    }
    out.push_str(&strip_unquoted(&text[cursor..]));
    (out != text).then_some(out)
}

/// Strip leaked markup from a finished message's text and reasoning before
/// it is kept, also on turns with a valid structured call. Rewritten
/// reasoning under an opaque signature is dropped; Chat Completions
/// reasoning-field names are replay markers and survive. `true`: something
/// was removed.
pub fn remove_dsml_leak(message: &mut AssistantMessage) -> bool {
    let mut changed = false;
    let api = message.api;
    message.content.retain_mut(|block| match block {
        Content::Text { text, .. } => match strip_dsml_tool_markup(text) {
            Some(stripped) => {
                changed = true;
                *text = stripped;
                !text.trim().is_empty()
            }
            None => true,
        },
        Content::Thinking { thinking, thinking_signature } => match strip_dsml_tool_markup(thinking) {
            Some(stripped) => {
                changed = true;
                let field = api == Api::OpenAiChat
                    && thinking_signature.as_deref().is_some_and(|sig| ["reasoning_content", "reasoning", "reasoning_text"].contains(&sig));
                *thinking = stripped;
                (thinking_signature.is_none() || field) && !thinking.trim().is_empty()
            }
            None => true,
        },
        _ => true,
    });
    changed
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const REPORTED_DSML_LEAK: &str = concat!(
        "<｜DSML｜tool_calls>\n",
        " <｜DSML｜invoke name=\"bash\">\n",
        " <｜DSML｜parameter name=\"i\" string=\"true\">Check Fedora 42 available packages</｜DSML｜parameter>\n",
        " <｜DSML｜parameter name=\"command\" string=\"true\">docker run --rm --platform linux/arm64 fedora:42 bash -c 'type python3; type git; type sed; type cp; ls /usr/bin/python3 2>/dev/null; rpm -qa | grep -E \"^python3|^git-|^sed-|^bash-\" | sort'</｜DSML｜parameter>\n",
        " <｜DSML｜parameter name=\"timeout\" string=\"false\">15</｜DSML｜parameter>\n",
        " </｜DSML｜invoke>\n",
        " </｜DSML｜tool_calls>",
    );
    const RESPELLED_TEMPLATE_ARGS: &str = r#"{"command":"grep -n \"report_endpoint_changes\" game.log","i":"Listing hotplug events"}"#;

    /// Feed `input` in `step`-character chunks: visible text and the calls.
    fn heal(input: &str, step: usize) -> (String, Vec<(String, Json)>) {
        let mut healing = DsmlHealing::default();
        let chars: Vec<char> = input.chars().collect();
        let mut events = Vec::new();
        for chunk in chars.chunks(step.max(1)) {
            events.extend(healing.feed(&chunk.iter().collect::<String>(), false));
        }
        events.extend(healing.flush());
        let mut visible = String::new();
        let mut calls = Vec::new();
        for event in events {
            match event {
                Healed::Text(text) => visible.push_str(&text),
                Healed::ToolCall { id, name, arguments } => {
                    assert!(id.starts_with("call_") && id.len() == 29, "{id}");
                    calls.push((name, serde_json::from_str(&arguments).unwrap()));
                }
                Healed::Thinking(_) => {}
            }
        }
        (visible, calls)
    }

    #[test]
    fn a_dsml_envelope_becomes_a_tool_call_whole_or_in_pieces() {
        for step in [REPORTED_DSML_LEAK.chars().count(), 7, 1] {
            let (visible, calls) = heal(REPORTED_DSML_LEAK, step);
            assert_eq!(visible, "", "step {step}");
            assert_eq!(calls.len(), 1);
            let (name, args) = &calls[0];
            assert_eq!(name, "bash");
            assert_eq!(args["i"], "Check Fedora 42 available packages");
            assert_eq!(args["timeout"], 15);
            assert!(args["command"].as_str().unwrap().contains(r#"grep -E "^python3|^git-|^sed-|^bash-""#));
        }
        let mut healing = DsmlHealing::default();
        let events = healing.feed(&format!("Before\n{REPORTED_DSML_LEAK}\nAfter"), false);
        assert!(
            matches!(&events[..], [Healed::Text(a), Healed::ToolCall { .. }, Healed::Text(b)] if a == "Before\n" && b == "\nAfter"),
            "{events:?}"
        );
        // A chunk with structured calls keeps those as the only calls.
        let mut healing = DsmlHealing::default();
        assert!(healing.feed(REPORTED_DSML_LEAK, true).is_empty());
        let (_, calls) = heal(
            "<|DSML|tool_calls><|DSML|invoke name=\"bash\"><|DSML|parameter name=\"cmd\" string=\"true\">ls -la</|DSML|parameter></|DSML|invoke></|DSML|tool_calls>",
            1000,
        );
        assert_eq!(calls, [("bash".to_owned(), json!({ "cmd": "ls -la" }))]);
    }

    #[test]
    fn what_cannot_be_healed_stays_for_leak_recovery() {
        let quoted = "之前这些源的完整 `<｜DSML｜tool_calls>` 信封显示为纯文本，工具从不执行。\n\n## Next section\nmore text";
        let (visible, calls) = heal(quoted, 7);
        assert_eq!((visible.as_str(), calls.len()), (quoted, 0));
        assert_eq!(strip_dsml_tool_markup(&visible), None);

        let (visible, _) = heal("Intro. <|DSML|tool_calls>broken call\n\nThe build passed.", 5);
        assert_eq!(strip_dsml_tool_markup(&visible).as_deref(), Some("Intro.\n\nThe build passed."));
        let (visible, _) = heal("Intro.<|DSML|tool_calls>broken</|DSML|tool_calls>Outro.", 6);
        assert_eq!(strip_dsml_tool_markup(&visible).as_deref(), Some("Intro.\n\nOutro."));

        // Cut off mid-envelope: nothing shows, no call.
        let cut: String = REPORTED_DSML_LEAK.chars().take(REPORTED_DSML_LEAK.chars().count() - 30).collect();
        assert_eq!(heal(&cut, 1000), (String::new(), Vec::new()));

        // Orphan closers are dropped; a malformed call's closers stay as its end marker.
        assert_eq!(heal("分析文本。\n\n</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>", 1000).0, "分析文本。\n\n\n\n");
        assert_eq!(heal("text</｜DSML｜parameter> \n  </|DSML|invoke>\n\tmore", 5).0, "text \n  \n\tmore");
        let malformed = "Intro.\nbash\n<｜DSML｜parameter name=\"command\" string=\"true\">echo hi</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>\nThe build passed.";
        let (visible, calls) = heal(malformed, 6);
        assert_eq!((visible.as_str(), calls.len()), (malformed, 0));
        assert_eq!(strip_dsml_tool_markup(&visible).as_deref(), Some("Intro.\n\nThe build passed."));
    }

    #[test]
    fn prose_and_partial_tags_stream_as_they_should() {
        let mut healing = DsmlHealing::default();
        assert_eq!(healing.feed("if a < b:\n    return a", false), [Healed::Text("if a < b:\n    return a".into())]);
        let mut healing = DsmlHealing::default();
        assert_eq!(healing.feed("run ", false), [Healed::Text("run ".into())]);
        assert!(healing.feed("<｜DSML｜tool", false).is_empty());
        assert!(healing.feed("_calls>", false).is_empty());
        let events = healing.feed(
            "<｜DSML｜invoke name=\"bash\"><｜DSML｜parameter name=\"cmd\">ls</｜DSML｜parameter></｜DSML｜invoke></｜DSML｜tool_calls>",
            false,
        );
        assert!(matches!(&events[..], [Healed::ToolCall { name, .. }] if name == "bash"));
        // `<think>` in content is reasoning.
        let mut healing = DsmlHealing::default();
        let mut events = healing.feed("<think>plan</think>Answer.", false);
        events.extend(healing.flush());
        assert_eq!(events, [Healed::Thinking("plan".into()), Healed::Text("Answer.".into())]);
    }

    #[test]
    fn respelled_template_calls_heal_char_by_char() {
        let leaks = [
            format!("\n\n<｜tool_calls_begin｜><｜tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}\n\n<｜tool_calls_end｜>"),
            format!(
                "\n\n<｜tool_calls_begin｜><tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}<｜tool_calls_end｜><｜tool_calls_end｜>"
            ),
            format!(
                "\n\n<｜tool▁calls_begin｜><｜tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}<｜tool_calls_end｜><｜tool_calls_end｜>"
            ),
        ];
        let expected: Json = serde_json::from_str(RESPELLED_TEMPLATE_ARGS).unwrap();
        for leak in &leaks {
            for step in [leak.chars().count(), 1] {
                let (visible, calls) = heal(leak, step);
                assert_eq!(visible.trim(), "", "{leak:?} step {step}");
                assert_eq!(calls, [("bash".to_owned(), expected.clone())], "{leak:?} step {step}");
            }
        }
        // Consecutive calls whose closes were skipped.
        let (visible, calls) = heal(
            r#"<｜tool_calls_begin｜><｜tool_call_begin｜>read<｜tool_sep｜>{"path":"a"}<｜tool_call_begin｜>read<｜tool_sep｜>{"path":"b"}<｜tool_calls_end｜>Done."#,
            1000,
        );
        assert_eq!(visible, "Done.");
        assert_eq!(calls.iter().map(|(_, args)| args.clone()).collect::<Vec<_>>(), [json!({ "path": "a" }), json!({ "path": "b" })]);
    }

    #[test]
    fn tokens_inside_json_strings_and_quoted_code_are_text() {
        let cases = [
            (
                "bash",
                json!({ "command": "grep -c \"<｜tool▁calls▁end｜>\\|<｜tool_call_begin｜>\\|<tool_call_end｜>\" agent.log" }),
                "<｜tool_calls_end｜>",
            ),
            ("write", json!({ "content": "x <｜tool▁calls▁end｜> <｜tool▁call▁begin｜> <tool_call_end｜> y" }), "<｜tool▁call▁end｜>"),
        ];
        for (name, args, close) in cases {
            let leak = format!("<｜tool_calls_begin｜><｜tool_call_begin｜>{name}<｜tool_sep｜>{args}{close}<｜tool_calls_end｜>");
            for step in [leak.chars().count(), 1] {
                assert_eq!(heal(&leak, step), (String::new(), vec![(name.to_owned(), args.clone())]), "{name} step {step}");
            }
        }
        let stray = "Hi.<｜tool▁calls▁begin｜>Hello world\nNext line.\n<｜tool▁sep｜>\n<｜end▁of▁sentence｜> Bye.<｜tool_call_begin｜";
        for step in [stray.chars().count(), 1] {
            assert_eq!(heal(stray, step), ("Hi.Hello world\nNext line. Bye.".to_owned(), Vec::new()), "step {step}");
        }
        let quoted = "The leak starts with `<｜tool_calls_begin｜>` and a ``<tool_call_begin｜>`` opener:\n\n```\n<｜tool_call_begin｜>bash<｜tool_sep｜>{}\n```\n\n";
        let call = format!("<｜tool_calls_begin｜><｜tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}<｜tool_calls_end｜>");
        let input = format!("{quoted}{call}");
        for step in [input.chars().count(), 1] {
            let (visible, calls) = heal(&input, step);
            assert_eq!(visible, quoted, "step {step}");
            assert_eq!(calls.len(), 1);
        }
        let call =
            format!("<｜tool_calls_begin｜><｜tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}\n\n<｜tool_calls_end｜>");
        let after = " Then `<｜tool_calls_begin｜>` stays.";
        for prose in ["Run the `grep first. ", "Run the `grep first.\n", "A ``x` run. ", "Run `"] {
            let input = format!("{prose}{call}{after}");
            for step in [input.chars().count(), 1] {
                let (visible, calls) = heal(&input, step);
                assert_eq!(visible, format!("{prose}{after}"), "{prose:?} step {step}");
                assert_eq!(calls.len(), 1);
            }
        }
        let kimi = r#"Kimi writes <|tool_call_begin|>functions.read:0<|tool_call_argument_begin|>{"path":"a"}<|tool_call_end|> here."#;
        assert_eq!(heal(kimi, 1000), (kimi.to_owned(), Vec::new()));
    }

    #[test]
    fn leaked_markup_is_stripped_from_the_kept_message() {
        let text = format!(
            "I'll grep the log.\n\n<｜tool_calls_begin｜><｜tool_call_begin｜>bash<｜tool_sep｜>{RESPELLED_TEMPLATE_ARGS}\n\n<｜tool_calls_end｜>\n\nThe log is large."
        );
        assert_eq!(strip_dsml_tool_markup(&text).as_deref(), Some("I'll grep the log.\n\nThe log is large."));
        assert_eq!(strip_dsml_tool_markup("The template opens calls with `<｜tool▁calls▁begin｜>`."), None);

        let mut message = AssistantMessage {
            content: vec![
                Content::Thinking {
                    thinking: "I should inspect the requested file.</｜｜DSML｜｜parameter>".into(),
                    thinking_signature: Some("reasoning".into()),
                },
                Content::Text { text: "<｜DSML｜tool_calls>\n<｜DSML｜parameter name=\"x\">".into(), text_signature: None },
                Content::ToolCall { id: "c".into(), name: "read".into(), arguments: json!({}), thought_signature: None },
            ],
            api: Api::OpenAiChat,
            provider: "openrouter".into(),
            model: "deepseek/deepseek-v4-pro".into(),
            usage: Default::default(),
            stop_reason: crate::types::StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 0,
        };
        assert!(remove_dsml_leak(&mut message));
        assert_eq!(message.content.len(), 2, "the markup-only text block goes");
        assert!(matches!(&message.content[0], Content::Thinking { thinking, .. } if thinking == "I should inspect the requested file."));
        assert!(!remove_dsml_leak(&mut message));
    }

    #[test]
    fn json_prefixes_classify_strictly() {
        assert_eq!(classify_json_prefix(r#"{"a": [1, "x"]}"#), JsonPrefix::Complete);
        assert_eq!(classify_json_prefix(r#"{"a": "unterminated"#), JsonPrefix::Prefix);
        assert_eq!(classify_json_prefix(r#"{"a": tr"#), JsonPrefix::Prefix);
        assert_eq!(classify_json_prefix(r#"{"a": 1} x"#), JsonPrefix::Invalid);
        assert_eq!(classify_json_prefix("{\"a\": \"raw\ncontrol\"}"), JsonPrefix::Invalid);
    }
}
