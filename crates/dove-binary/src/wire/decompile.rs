//! `decompile`: a function's pseudocode, page by page, each line citing the
//! instructions it came from and, with token evidence, every token's kind,
//! basis (observed, derived, assumed) and the address it names.
//!
//! Token layout (Zword's `src/decompile/tokens.rs`): `[start, len, kind,
//! origin, basis]`, then, only when set, a flag word and the flagged fields
//! in flag order: bit 0 the origin set was cut (no field), bit 1 an entity
//! as `kind, value`, bit 2 an assumption ID. Kinds and bases are indices
//! into append-only lists, so an unknown one is read as unknown.

use std::ops::Range;

use serde_json::{Value, json};

use super::common::{
    BinaryRef, Preparing, ReplyError, Status, hex, malformed_rows, page_number, parse_address, partial_reasons, reply_error, reply_message,
    store_note, string_list,
};
use super::settle::{Settled, settle};
use super::text;
use crate::CallError;

/// What each line carries besides its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// `with_evidence`: the line's source, call sites and tokens.
    Tokens,
    /// `compact_evidence`: the line's source and call sites only (smaller;
    /// the engine asks for it when a line does not fit a page).
    Lines,
}

/// `decompile` arguments for one page.
#[derive(Debug, Clone, PartialEq)]
pub struct Decompile {
    pub binary: BinaryRef,
    /// An address in the function.
    pub address: u64,
    /// The first line.
    pub offset: usize,
    pub evidence: Evidence,
    pub budget_ms: u64,
    /// Pseudocode bytes per page.
    pub max_bytes: usize,
    /// JSON bytes per reply.
    pub max_reply_bytes: usize,
    /// This page's reply budget was raised once already.
    budget_raised: bool,
}

/// What to do after one reply of a [`Decompile`] page.
#[derive(Debug, Clone)]
pub enum Step {
    Page(Box<Decompilation>),
    /// Call again with [`Decompile::arguments`] (now possibly with a larger
    /// budget or compact evidence) after `after_ms`.
    Again {
        after_ms: u64,
        preparing: Option<Preparing>,
    },
    Failed(String),
}

impl Decompile {
    /// Pseudocode bytes per page: about a thousand lines, so a large
    /// function shows its first page quickly and the rest follows.
    pub const MAX_BYTES: usize = 64 * 1024;
    /// The engine's reply bound. Token evidence makes the JSON several
    /// times larger than the text.
    pub const REPLY_BYTES: usize = 1536 * 1024;

    pub fn new(binary: BinaryRef, address: u64) -> Decompile {
        Decompile {
            binary,
            address,
            offset: 0,
            evidence: Evidence::Tokens,
            budget_ms: super::common::PREPARE_BUDGET_MS,
            max_bytes: Self::MAX_BYTES,
            max_reply_bytes: Self::REPLY_BYTES,
            budget_raised: false,
        }
    }

    pub fn arguments(&self) -> Value {
        let mut arguments = json!({
            "address": hex(self.address),
            "detail": "full",
            "budget_ms": self.budget_ms,
            "max_bytes": self.max_bytes,
            "max_reply_bytes": self.max_reply_bytes,
        });
        match self.evidence {
            Evidence::Tokens => arguments["with_evidence"] = json!(true),
            Evidence::Lines => arguments["compact_evidence"] = json!(true),
        }
        if self.offset > 0 {
            arguments["offset"] = json!(self.offset);
        }
        self.binary.insert(&mut arguments);
        arguments
    }

    /// Read the outcome of a call with [`Self::arguments`]. A budget refusal
    /// adjusts this request (once per page) and asks for the call again.
    pub fn read(&mut self, reply: Result<Value, CallError>) -> Step {
        match settle(reply) {
            Settled::Answer(reply) => {
                let page = Decompilation::parse(&reply);
                match page.next_offset {
                    Some(next) if next <= self.offset => {
                        Step::Failed(format!("The pseudocode page at line {} did not advance.", self.offset))
                    }
                    _ => Step::Page(Box::new(page)),
                }
            }
            Settled::Again { after_ms, preparing } => Step::Again { after_ms, preparing },
            Settled::TooLarge(refusal) => match self.raise_budget(&refusal) {
                Ok(()) => Step::Again { after_ms: 0, preparing: None },
                Err(message) => Step::Failed(message),
            },
            Settled::Failed(message) => Step::Failed(message),
        }
    }

    /// The request for the page after `page`, if there is one.
    pub fn next_page(&self, page: &Decompilation) -> Option<Decompile> {
        let offset = page.next_offset.filter(|next| *next > self.offset)?;
        Some(Decompile { offset, budget_raised: false, ..self.clone() })
    }

    fn raise_budget(&mut self, refusal: &Value) -> Result<(), String> {
        let Some(ReplyError::BudgetTooSmall { offset, required, maximum }) = reply_error(refusal) else {
            return Err(reply_message(refusal, "The pseudocode page did not fit the reply."));
        };
        if self.budget_raised {
            return Err(format!("The pseudocode at line {} did not fit even a larger reply.", self.offset));
        }
        if offset.is_some_and(|offset| offset != self.offset as u64) || refusal["rows_returned"].as_u64().unwrap_or(0) != 0 {
            return Err(format!("The engine refused the pseudocode page at line {} inconsistently.", self.offset));
        }
        self.budget_raised = true;
        let maximum = maximum.unwrap_or(Self::REPLY_BYTES as u64).min(Self::REPLY_BYTES as u64);
        match required {
            // A line too large for token evidence still fits as its text
            // and sources; so does a page the engine wants compact.
            None => self.evidence = Evidence::Lines,
            Some(required) if required > maximum => {
                if self.evidence == Evidence::Lines {
                    return Err(format!("The pseudocode at line {} is larger than a reply can hold ({required} bytes).", self.offset));
                }
                self.evidence = Evidence::Lines;
                self.budget_raised = false;
            }
            Some(required) if required <= self.max_reply_bytes as u64 => {
                return Err("The engine refused a page that fits its own budget.".to_owned());
            }
            Some(required) => self.max_reply_bytes = usize::try_from(required).unwrap_or(Self::REPLY_BYTES),
        }
        Ok(())
    }
}

/// Original instruction bytes a pseudocode line cites (observed).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceSpan {
    pub address: u64,
    pub size: u64,
    /// Hexadecimal digits, possibly spaced.
    pub bytes: String,
    /// A call through a register or memory.
    pub indirect: bool,
    /// A tail call (a jump that leaves the function).
    pub tail: bool,
}

/// Instruction bytes as hex digits; anything else is not evidence, and must
/// not be turned into plausible hex by escaping.
pub(super) fn instruction_bytes(value: &Value) -> Option<String> {
    let bytes = value["bytes"].as_str().unwrap_or_default();
    (bytes.len() <= 4096 && bytes.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b' ')).then(|| bytes.to_owned())
}

/// The size of `bytes` (hex digits) in bytes.
pub(super) fn hex_size(bytes: &str) -> u64 {
    (bytes.bytes().filter(u8::is_ascii_hexdigit).count() / 2) as u64
}

impl SourceSpan {
    pub fn parse(value: &Value) -> Option<SourceSpan> {
        let address = parse_address(&value["address"]).or_else(|| parse_address(&value["instruction_address"]))?;
        let bytes = instruction_bytes(value)?;
        let size = value["size"].as_u64().unwrap_or_else(|| hex_size(&bytes));
        Some(SourceSpan {
            address,
            size,
            bytes,
            indirect: value["indirect"].as_bool().unwrap_or(false),
            tail: value["tail"].as_bool().unwrap_or(false),
        })
    }

    pub fn contains(&self, address: u64) -> bool {
        address.checked_sub(self.address).is_some_and(|offset| offset < self.size.max(1))
    }
}

/// What a token is, as the engine classified it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Keyword,
    Local,
    Param,
    Global,
    Function,
    Import,
    Literal,
    String,
    Operator,
    Type,
    Field,
    Label,
    Intrinsic,
    Unknown,
    Punct,
}

impl TokenKind {
    const ALL: [TokenKind; 15] = [
        TokenKind::Keyword,
        TokenKind::Local,
        TokenKind::Param,
        TokenKind::Global,
        TokenKind::Function,
        TokenKind::Import,
        TokenKind::Literal,
        TokenKind::String,
        TokenKind::Operator,
        TokenKind::Type,
        TokenKind::Field,
        TokenKind::Label,
        TokenKind::Intrinsic,
        TokenKind::Unknown,
        TokenKind::Punct,
    ];

    /// The kind at `index`; one a newer engine added is unknown.
    pub fn from_index(index: u64) -> TokenKind {
        usize::try_from(index).ok().and_then(|index| Self::ALL.get(index)).copied().unwrap_or(TokenKind::Unknown)
    }

    pub fn label(self) -> &'static str {
        match self {
            TokenKind::Keyword => "keyword",
            TokenKind::Local => "local",
            TokenKind::Param => "parameter",
            TokenKind::Global => "global",
            TokenKind::Function => "function",
            TokenKind::Import => "import",
            TokenKind::Literal => "literal",
            TokenKind::String => "string",
            TokenKind::Operator => "operator",
            TokenKind::Type => "type",
            TokenKind::Field => "field",
            TokenKind::Label => "label",
            TokenKind::Intrinsic => "intrinsic",
            TokenKind::Unknown => "unknown",
            TokenKind::Punct => "punctuation",
        }
    }
}

/// How a token was derived from the instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Basis {
    /// Read from the instructions as they are.
    Observed,
    /// Computed from observed facts.
    Derived,
    /// Taken on a convention (a calling convention, an argument count).
    Assumed,
    Unknown,
}

impl Basis {
    pub fn from_index(index: u64) -> Basis {
        match index {
            0 => Basis::Observed,
            1 => Basis::Derived,
            2 => Basis::Assumed,
            _ => Basis::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Basis::Observed => "observed",
            Basis::Derived => "derived",
            Basis::Assumed => "assumed",
            Basis::Unknown => "unknown",
        }
    }
}

/// What a token names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entity {
    /// An IR value.
    Value(u32),
    /// A recovered variable.
    Variable(u32),
    /// A code or data address in the image.
    Address(u64),
}

const FLAG_TRUNCATED: u64 = 1;
const FLAG_ENTITY: u64 = 2;
const FLAG_ASSUMPTION: u64 = 4;

/// One token of a pseudocode line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Byte range in [`PseudoLine::text`].
    pub range: Range<usize>,
    pub kind: TokenKind,
    /// The instructions it came from: an ID into the decompilation's origin
    /// table.
    pub origin: u32,
    pub basis: Basis,
    /// The origin set was cut to its size bound.
    pub origin_truncated: bool,
    pub entity: Option<Entity>,
    /// The assumption it rests on: an ID into the decompilation's table.
    pub assumption: Option<u32>,
}

impl Token {
    /// A token array as the engine writes it, its range still in the line's
    /// original bytes.
    pub fn parse(value: &Value) -> Option<Token> {
        let fields = value.as_array()?;
        let number = |index: usize| fields.get(index).and_then(Value::as_u64);
        let start = usize::try_from(number(0)?).ok()?;
        let end = start.checked_add(usize::try_from(number(1)?).ok()?)?;
        let mut token = Token {
            range: start..end,
            kind: TokenKind::from_index(number(2)?),
            origin: u32::try_from(number(3)?).ok()?,
            basis: Basis::from_index(number(4)?),
            origin_truncated: false,
            entity: None,
            assumption: None,
        };
        let Some(flags) = fields.get(5) else {
            return Some(token);
        };
        // Flags a newer engine added put their fields after these ones.
        let flags = flags.as_u64()?;
        token.origin_truncated = flags & FLAG_TRUNCATED != 0;
        let mut at = 6;
        if flags & FLAG_ENTITY != 0 {
            let kind = number(at)?;
            let value = fields.get(at + 1)?;
            token.entity = match kind {
                0 => Some(Entity::Value(u32::try_from(value.as_u64()?).ok()?)),
                1 => Some(Entity::Variable(u32::try_from(value.as_u64()?).ok()?)),
                // An address at or above 2^53 is a "0x…" string.
                2 => Some(Entity::Address(parse_address(value)?)),
                _ => None,
            };
            at += 2;
        }
        if flags & FLAG_ASSUMPTION != 0 {
            token.assumption = Some(u32::try_from(number(at)?).ok()?);
        }
        Some(token)
    }

    /// The address the token names, when it names one.
    pub fn address(&self) -> Option<u64> {
        match self.entity {
            Some(Entity::Address(address)) => Some(address),
            _ => None,
        }
    }

    /// Anything but plain observation.
    pub fn inferred(&self) -> bool {
        self.basis != Basis::Observed || self.assumption.is_some()
    }
}

/// One line of pseudocode with the instructions it cites.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PseudoLine {
    /// The line as shown: escaped ([`text::line`]); token ranges index it.
    pub text: String,
    /// The line with the current annotated names, when it differs.
    /// Tokens do not index it.
    pub annotated_text: Option<String>,
    /// The original of the line shown, only when escaping changed it.
    pub raw_text: Option<String>,
    /// Sorted, non-overlapping and non-empty, on character boundaries of
    /// `text`.
    pub tokens: Vec<Token>,
    /// The lowest-address instruction the line cites.
    pub source: Option<SourceSpan>,
    /// Call instructions on the line.
    pub call_sites: Vec<SourceSpan>,
    /// A separate branch instruction for a condition.
    pub control: Option<SourceSpan>,
}

impl PseudoLine {
    /// A line and how many of its tokens could not be read.
    pub fn parse(value: &Value) -> (PseudoLine, usize) {
        if let Some(text) = value.as_str() {
            return (Self::plain(text), 0);
        }
        let raw = value["text"].as_str().unwrap_or_default();
        let mut line = Self::plain(raw);
        if let Some(annotated) = value["annotated_text"].as_str()
            && annotated != raw
        {
            let (shown, original) = text::listing(annotated);
            line.annotated_text = Some(shown);
            line.raw_text = original;
        }
        let rows = value["tokens"].as_array().map_or(&[][..], Vec::as_slice);
        let (tokens, skipped) = line_tokens(raw, &line.text, rows);
        line.tokens = tokens;
        line.source = SourceSpan::parse(&value["source"]);
        line.call_sites =
            value["call_sites"].as_array().map(|sites| sites.iter().filter_map(SourceSpan::parse).collect()).unwrap_or_default();
        // With token evidence the branch comes as a plain address.
        line.control = SourceSpan::parse(&value["control_source"]).or_else(|| {
            let address = parse_address(&value["control_address"])?;
            Some(SourceSpan { address, size: 1, ..SourceSpan::default() })
        });
        (line, skipped)
    }

    pub fn plain(raw: &str) -> PseudoLine {
        let (text, raw_text) = text::listing(raw);
        PseudoLine { text, raw_text, ..PseudoLine::default() }
    }

    /// The text to display: the annotated line when there is one.
    pub fn shown(&self) -> &str {
        self.annotated_text.as_deref().unwrap_or(&self.text)
    }

    /// The tokens of [`Self::shown`] (none for an annotated line).
    pub fn shown_tokens(&self) -> &[Token] {
        if self.annotated_text.is_some() { &[] } else { &self.tokens }
    }

    /// The text to copy: the original when escaping changed it.
    pub fn copy_text(&self) -> &str {
        self.raw_text.as_deref().unwrap_or_else(|| self.shown())
    }

    /// Every cited instruction, lowest first.
    pub fn cited(&self) -> Vec<&SourceSpan> {
        let mut spans: Vec<&SourceSpan> = self.source.iter().chain(self.call_sites.iter()).chain(self.control.iter()).collect();
        spans.sort_by_key(|span| span.address);
        spans.dedup_by_key(|span| span.address);
        spans
    }

    /// The line cites the instruction at `address`.
    pub fn cites(&self, address: u64) -> bool {
        self.source.iter().chain(self.call_sites.iter()).chain(self.control.iter()).any(|span| span.contains(address))
    }

    /// The token at byte `at` of [`Self::shown`].
    pub fn token_at(&self, at: usize) -> Option<&Token> {
        let tokens = self.shown_tokens();
        let index = tokens.partition_point(|token| token.range.end <= at);
        tokens.get(index).filter(|token| token.range.contains(&at))
    }
}

/// The tokens of a line, moved from `raw`'s bytes to `shown`'s (its
/// escaped form), and how many could not be placed. Empty tokens mark
/// elided text and have nothing to show; overlapping ones are dropped.
fn line_tokens(raw: &str, shown: &str, rows: &[Value]) -> (Vec<Token>, usize) {
    let mut skipped = 0;
    let mut tokens: Vec<Token> = Vec::with_capacity(rows.len());
    let offsets = (raw != shown).then(|| ShownOffsets::new(raw, shown));
    for row in rows {
        let Some(mut token) = Token::parse(row) else {
            skipped += 1;
            continue;
        };
        if token.range.is_empty() {
            continue;
        }
        if token.range.end > raw.len() || !raw.is_char_boundary(token.range.start) || !raw.is_char_boundary(token.range.end) {
            skipped += 1;
            continue;
        }
        if let Some(offsets) = &offsets {
            // Past a cut line's end: not shown.
            let (Some(start), Some(end)) = (offsets.get(token.range.start), offsets.get(token.range.end)) else {
                continue;
            };
            token.range = start..end;
        }
        tokens.push(token);
    }
    tokens.sort_by_key(|token| token.range.start);
    let mut end = 0;
    tokens.retain(|token| {
        let keep = token.range.start >= end;
        if keep {
            end = token.range.end;
        }
        keep
    });
    (tokens, skipped)
}

/// Where each character boundary of a line lands once escaped.
struct ShownOffsets {
    /// (raw byte, shown byte) at every character boundary of the shown part.
    boundaries: Vec<(usize, usize)>,
}

impl ShownOffsets {
    fn new(raw: &str, shown: &str) -> ShownOffsets {
        let mut boundaries = Vec::with_capacity(raw.len() + 1);
        let mut at: usize = 0;
        let mut buffer = [0; 4];
        let mut truncated = false;
        for (index, c) in raw.char_indices() {
            let piece = text::line(c.encode_utf8(&mut buffer));
            if shown.get(at..at.saturating_add(piece.len())) != Some(piece.as_str()) {
                if at <= shown.len() && shown.is_char_boundary(at) {
                    boundaries.push((index, at));
                }
                truncated = true;
                break;
            }
            boundaries.push((index, at));
            at += piece.len();
        }
        if !truncated && at <= shown.len() && shown.is_char_boundary(at) {
            boundaries.push((raw.len(), at));
        }
        ShownOffsets { boundaries }
    }

    fn get(&self, raw: usize) -> Option<usize> {
        let index = self.boundaries.binary_search_by_key(&raw, |(raw, _)| *raw).ok()?;
        Some(self.boundaries[index].1)
    }
}

/// A `decompile` answer, or several pages of one joined.
#[derive(Debug, Clone, Default)]
pub struct Decompilation {
    pub status: Status,
    pub binary_id: Option<String>,
    /// The function entry the engine resolved.
    pub address: Option<u64>,
    pub name: Option<String>,
    pub annotated_name: Option<String>,
    /// Pseudocode coverage (`decompilation.status`).
    pub coverage_status: Status,
    pub ir_status: Status,
    pub graph_status: Status,
    /// The overall analysis state (`analysis_status`).
    pub analysis_status: Status,
    /// The lowest confidence grade (`confidence.min`).
    pub confidence: Option<String>,
    pub lines: Vec<PseudoLine>,
    /// The function's line count.
    pub total_lines: Option<usize>,
    pub next_offset: Option<usize>,
    pub partial_reasons: Vec<String>,
    /// What the engine says is inferred.
    pub inferred: Vec<String>,
    pub artifact_id: Option<String>,
    pub graph_artifact_id: Option<String>,
    pub abi_assumed_calls: usize,
    pub heuristic_arity_calls: usize,
    /// Instructions the pseudocode does not model, `address text`.
    pub unmodeled: Vec<String>,
    pub warnings: Vec<String>,
    pub preparing: Option<Preparing>,
    pub message: Option<String>,
    /// The engine's explanation of the coverage status.
    pub note: Option<String>,
    /// Set when the saved records are not authenticated.
    pub store_note: Option<String>,
}

fn count_or_len(value: &Value) -> usize {
    value.as_u64().and_then(|count| usize::try_from(count).ok()).or_else(|| value.as_array().map(Vec::len)).unwrap_or(0)
}

impl Decompilation {
    pub fn parse(reply: &Value) -> Decompilation {
        let status = Status::parse(&reply["status"]);
        let decompilation = &reply["decompilation"];
        let function = &reply["function"];
        let mut skipped_tokens = 0;
        let lines: Vec<PseudoLine> = match &reply["lines"] {
            Value::Array(rows) => rows
                .iter()
                .map(|row| {
                    let (line, skipped) = PseudoLine::parse(row);
                    skipped_tokens += skipped;
                    line
                })
                .collect(),
            _ => reply["text"]
                .as_str()
                .or_else(|| reply["pseudocode"].as_str())
                .map(|text| text.lines().map(PseudoLine::plain).collect())
                .unwrap_or_default(),
        };
        let mut partial = partial_reasons(reply);
        partial.extend(partial_reasons(decompilation));
        let unmodeled = decompilation["unmodeled_instructions"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| text::line(&format!("{} {}", row["address"].as_str().unwrap_or("?"), row["text"].as_str().unwrap_or(""))))
                    .collect()
            })
            .unwrap_or_default();
        let mut warnings = string_list(&reply["warnings"]);
        warnings.extend(string_list(&decompilation["warnings"]));
        if skipped_tokens > 0 {
            warnings.insert(0, malformed_rows(skipped_tokens, "token"));
        }
        let address = parse_address(&reply["address"]).or_else(|| parse_address(&function["address"]));
        let name = function["name"].as_str().or_else(|| reply["name"].as_str()).map(text::label).or_else(|| {
            // The signature's function token names the entry.
            let entry = address?;
            lines.iter().take(8).find_map(|line| {
                let token = line.tokens.iter().find(|token| token.kind == TokenKind::Function && token.address() == Some(entry))?;
                Some(line.text[token.range.clone()].to_owned())
            })
        });
        Decompilation {
            preparing: (status == Status::Preparing).then(|| Preparing::parse(reply)),
            status,
            binary_id: reply["binary_id"].as_str().or_else(|| reply["resolved_input"]["binary_id"].as_str()).map(text::raw),
            address,
            name,
            annotated_name: reply["annotations"]["function"]["name"]
                .as_str()
                .or_else(|| function["annotation"]["name"].as_str())
                .map(text::label),
            coverage_status: Status::parse(&decompilation["status"]),
            ir_status: Status::parse(&decompilation["ir_status"]),
            graph_status: Status::parse(&reply["graph"]["status"]),
            analysis_status: Status::parse(&reply["analysis_status"]),
            confidence: match &decompilation["confidence"] {
                Value::Null => None,
                Value::String(grade) => Some(text::label(grade)),
                Value::Object(fields) => fields.get("min").and_then(Value::as_str).map(text::label),
                other => Some(text::label(&other.to_string())),
            },
            total_lines: page_number(&reply["total"])
                .or_else(|| page_number(&reply["total_lines"]))
                .or_else(|| page_number(&decompilation["line_count"])),
            lines,
            next_offset: page_number(&reply["next_offset"]),
            partial_reasons: partial,
            inferred: string_list(&reply["inferred"]),
            artifact_id: decompilation["artifact_id"].as_str().map(text::raw),
            graph_artifact_id: decompilation["graph_artifact_id"].as_str().map(text::raw),
            abi_assumed_calls: count_or_len(&decompilation["abi_assumed_calls"])
                .max(count_or_len(&decompilation["confidence"]["abi_assumed_calls"]))
                .max(count_or_len(&reply["abi_assumed_calls"])),
            heuristic_arity_calls: count_or_len(&decompilation["heuristic_arity_calls"])
                .max(count_or_len(&decompilation["confidence"]["heuristic_arity_calls"]))
                .max(count_or_len(&reply["heuristic_arity_calls"])),
            unmodeled,
            warnings,
            message: reply["message"].as_str().map(text::label),
            note: decompilation["note"].as_str().map(text::label),
            store_note: store_note(reply),
        }
    }

    /// Add the next page's lines. A page of a different decompilation (the
    /// function was analysed again between pages) is refused.
    pub fn append(&mut self, page: Decompilation) -> Result<(), String> {
        if page.artifact_id.is_some() && self.artifact_id.is_some() && page.artifact_id != self.artifact_id {
            return Err("The function was analysed again while its pages loaded.".to_owned());
        }
        self.lines.extend(page.lines);
        self.next_offset = page.next_offset;
        for warning in page.warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
        if page.status == Status::Partial {
            self.status = Status::Partial;
        }
        Ok(())
    }

    /// Every line loaded.
    pub fn is_whole(&self) -> bool {
        self.next_offset.is_none()
    }

    /// The address of line `index`'s own instruction: the first it cites
    /// that no line before it does (an `if` on a call's result is read from
    /// that call, which the line before cites too: its own is its compare
    /// or its call); else its source, else the first it cites.
    pub fn own_address(&self, index: usize) -> Option<u64> {
        let line = self.lines.get(index)?;
        let earlier = &self.lines[..index];
        let cited = line.cited();
        cited
            .iter()
            .map(|span| span.address)
            .find(|address| !earlier.iter().any(|before| before.cites(*address)))
            .or_else(|| line.source.as_ref().or(cited.first().copied()).map(|span| span.address))
    }

    /// The line for an instruction no line cites: of the lines citing the
    /// closest instruction at or before `address`, the first read from it
    /// (its source), else the first citing it. A compare after a call reads
    /// in the `if` on the call's result rather than the call's line or a
    /// later use of the result; an instruction after a call no other line
    /// is read from, in the call's line.
    pub fn line_near(&self, address: u64) -> Option<usize> {
        let closest = self.lines.iter().flat_map(PseudoLine::cited).map(|span| span.address).filter(|at| *at <= address).max()?;
        self.lines
            .iter()
            .position(|line| line.source.as_ref().is_some_and(|source| source.address == closest))
            .or_else(|| self.lines.iter().position(|line| line.cited().iter().any(|span| span.address == closest)))
    }

    /// The first line citing the instruction at `address`.
    pub fn line_citing(&self, address: u64) -> Option<usize> {
        self.lines
            .iter()
            .position(|line| line.source.as_ref().is_some_and(|source| source.contains(address)))
            .or_else(|| self.lines.iter().position(|line| line.cites(address)))
    }

    /// The whole pseudocode, as the engine wrote it, for Copy.
    pub fn copy_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line.copy_text());
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    /// The first page of a large function, shaped as findstr.exe's
    /// `sub_140005384` answered.
    fn first_page() -> Value {
        json!({
            "address": "0x140005384", "analysis_status": "partial", "binary_id": ID, "complete_text": false,
            "decompilation": {
                "artifact_id": "d108", "graph_artifact_id": "60ca", "ir_status": "partial", "line_count": 646, "status": "complete",
                "confidence": {"abi_assumed_calls": 130, "heuristic_arity_calls": 61, "min": "low"},
                "note": "This status describes pseudocode coverage. Some calls use an inferred calling convention or argument count."
            },
            "graph": {"status": "partial"}, "inferred": ["pseudocode"],
            "lines": [
                {"source": null, "text": "// assumes: microsoft_x64 at 130 calls", "tokens": [[0, 38, 14, 0, 2, 4, 0]]},
                {"source": null, "text": "uint64_t sub_140005384(uint32_t rcx, uint64_t *rdx) {",
                 "tokens": [[0, 8, 9, 0, 2], [9, 13, 4, 0, 1, 2, 2, 5368730500u64], [32, 3, 2, 0, 2], [47, 3, 2, 0, 2]]},
                {"source": {"address": "0x1400053b6", "bytes": "4c63e1", "size": 3}, "text": "    int64_t v1 = (int32_t)rcx;",
                 "tokens": [[4, 7, 9, 2, 2], [12, 2, 1, 2, 1, 2, 1, 1], [17, 0, 9, 2, 1], [17, 9, 9, 2, 1], [26, 3, 2, 0, 1]]},
                {"call_sites": [{"address": "0x1400053ea", "bytes": "e83f120000", "indirect": false, "size": 5, "tail": false}],
                 "source": {"address": "0x140005389", "bytes": "55", "size": 1}, "source_is": "lowest_cited_instruction",
                 "text": "    memset(rsp - 0x4d8, 0, 0x140);",
                 "tokens": [[4, 6, 4, 11, 0, 2, 2, 5368735278u64], [10, 1, 14, 11, 2, 4, 0], [11, 3, 3, 0, 1]]}
            ],
            "next_call": {"tool": "decompile", "arguments": {"address": "0x140005384", "binary_id": ID, "offset": 4, "with_evidence": true}},
            "next_offset": 4, "status": "complete"
        })
    }

    #[test]
    fn a_conditions_branch_is_read_as_a_plain_address_too() {
        // A condition and its branch, as token evidence writes them.
        let (line, _) = PseudoLine::parse(&json!({
            "text": "    if (v2 != 0xffffffffffffffff) {",
            "source": {"address": "0x18000125c", "bytes": "4883f8ff", "size": 4},
            "control_address": "0x18000126f"
        }));
        assert_eq!(line.control.as_ref().map(|control| control.address), Some(0x18000126f));
        assert!(line.cites(0x18000126f));
        assert_eq!(line.cited().len(), 2);
    }

    #[test]
    fn a_page_reads_its_lines_sources_and_status() {
        let page = Decompilation::parse(&first_page());
        assert_eq!(page.status, Status::Complete);
        assert_eq!(page.analysis_status, Status::Partial);
        assert_eq!(page.ir_status, Status::Partial);
        assert_eq!(page.graph_status, Status::Partial);
        assert_eq!(page.address, Some(0x1_4000_5384));
        assert_eq!(page.confidence.as_deref(), Some("low"));
        assert_eq!((page.abi_assumed_calls, page.heuristic_arity_calls), (130, 61));
        assert_eq!(page.total_lines, Some(646));
        assert_eq!(page.next_offset, Some(4));
        assert_eq!(page.lines.len(), 4);
        // No `function` object: the signature's function token names it.
        assert_eq!(page.name.as_deref(), Some("sub_140005384"));
        let call = &page.lines[3];
        assert_eq!(call.source.as_ref().map(|source| source.address), Some(0x1_4000_5389));
        assert_eq!(
            call.call_sites[0],
            SourceSpan { address: 0x1_4000_53ea, size: 5, bytes: "e83f120000".to_owned(), indirect: false, tail: false }
        );
        assert_eq!(call.cited().iter().map(|span| span.address).collect::<Vec<_>>(), [0x1_4000_5389, 0x1_4000_53ea]);
        assert!(call.cites(0x1_4000_53ec) && !call.cites(0x1_4000_53ef));
        assert_eq!(page.line_citing(0x1_4000_53ea), Some(3));
        assert_eq!(page.line_citing(0x1_4000_53ef), None);
        assert_eq!(page.line_near(0x1_4000_53ef), Some(3), "after the call: the call's line");
        assert_eq!(page.line_near(0x1_4000_0000), None, "before every line");
        // notepad's detect_encoding, its shape: the call's line, the `if` on
        // its result and a later use, each read from the call; the compare
        // after it is cited by none.
        let span = |address: u64| SourceSpan { address, size: 6, bytes: String::new(), indirect: false, tail: false };
        let line = |source: u64, calls: &[u64]| PseudoLine {
            source: Some(span(source)),
            call_sites: calls.iter().map(|address| span(*address)).collect(),
            ..PseudoLine::default()
        };
        let shape = Decompilation {
            lines: vec![line(0x34, &[0x5c]), line(0x5c, &[]), line(0x1a, &[]), line(0x5c, &[0x13f])],
            ..Decompilation::default()
        };
        assert_eq!(shape.line_near(0x6b), Some(1), "the compare is the if's");
        // C3's `if (memcmp(v1 + 0x101, …))`: read from the call before it,
        // its own instruction is its call.
        let check =
            Decompilation { lines: vec![line(0x449, &[0x449]), line(0x449, &[0x46a]), PseudoLine::default()], ..Decompilation::default() };
        assert_eq!((check.own_address(0), check.own_address(1), check.own_address(2)), (Some(0x449), Some(0x46a), None));
        assert_eq!(shape.own_address(1), Some(0x5c), "nothing of its own: its source");
        assert!(page.warnings.is_empty());
    }

    #[test]
    fn tokens_decode_kind_basis_entity_and_assumption() {
        let page = Decompilation::parse(&first_page());
        let signature = &page.lines[1];
        let function = &signature.tokens[1];
        assert_eq!(&signature.text[function.range.clone()], "sub_140005384");
        assert_eq!((function.kind, function.basis), (TokenKind::Function, Basis::Derived));
        assert_eq!(function.address(), Some(0x1_4000_5384));
        assert_eq!(signature.tokens[0].kind, TokenKind::Type);
        assert_eq!(signature.tokens[2].basis, Basis::Assumed);
        assert!(signature.tokens[2].inferred());
        // A variable entity is not an address.
        let local = &page.lines[2].tokens[1];
        assert_eq!((local.kind, local.entity, local.address()), (TokenKind::Local, Some(Entity::Variable(1)), None));
        // The empty token (an elided cast) is not kept.
        assert_eq!(page.lines[2].tokens.len(), 4);
        let comment = &page.lines[0].tokens[0];
        assert_eq!((comment.kind, comment.assumption), (TokenKind::Punct, Some(0)));
        assert!(comment.inferred());
        assert_eq!(page.lines[3].token_at(5).map(|token| token.kind), Some(TokenKind::Function));
        assert_eq!(page.lines[3].token_at(3), None);
    }

    #[test]
    fn wide_addresses_and_newer_fields_are_read() {
        // At or above 2^53 the engine writes the address as a string.
        let token = Token::parse(&json!([0, 4, 3, 7, 0, 2, 2, "0xfffff80000001000"])).unwrap();
        assert_eq!(token.address(), Some(0xffff_f800_0000_1000));
        // Truncated origin, entity and assumption, in flag order.
        let token = Token::parse(&json!([2, 3, 5, 9, 1, 7, 2, 4096, 3])).unwrap();
        assert!(token.origin_truncated);
        assert_eq!((token.kind, token.address(), token.assumption), (TokenKind::Import, Some(4096), Some(3)));
        // A kind, basis or flag a newer engine added does not lose the token.
        let token = Token::parse(&json!([0, 1, 99, 0, 9, 8 | 4, 5, 77])).unwrap();
        assert_eq!((token.kind, token.basis, token.assumption), (TokenKind::Unknown, Basis::Unknown, Some(5)));
        // Missing flagged fields or a negative start are malformed.
        assert_eq!(Token::parse(&json!([0, 1, 0, 0, 0, 2, 2])), None);
        assert_eq!(Token::parse(&json!([-1, 1, 0, 0, 0])), None);
        assert_eq!(Token::parse(&json!({"start": 0})), None);
    }

    #[test]
    fn tokens_follow_escaped_text_and_bad_ranges_are_reported() {
        // The string holds a direction override: escaping it moves every
        // later token.
        let raw = "f(\"a\u{202e}b\", x);";
        let x = raw.find('x').unwrap();
        let line = json!({"text": raw, "tokens": [[0, 1, 4, 0, 0], [2, 7, 7, 0, 0], [x, 1, 1, 0, 0], [x, 9, 1, 0, 0], [3, 1, 8, 0, 0]]});
        let reply = json!({"status": "complete", "lines": [line]});
        let page = Decompilation::parse(&reply);
        let line = &page.lines[0];
        assert_eq!(line.text, r#"f("a\u{202e}b", x);"#);
        assert_eq!(line.raw_text.as_deref(), Some(raw));
        let shown: Vec<&str> = line.tokens.iter().map(|token| &line.text[token.range.clone()]).collect();
        // The overlapping token is dropped, the one past the end reported.
        assert_eq!(shown, ["f", r#""a\u{202e}b""#, "x"]);
        assert_eq!(page.warnings, ["Could not read 1 malformed token row."]);
        assert_eq!(page.status, Status::Complete);
    }

    #[test]
    fn a_page_without_evidence_reads_its_text() {
        let page = Decompilation::parse(&json!({"status": "complete", "pseudocode": "int f() {\n    return 1;\n}", "offset": 40}));
        assert_eq!(page.lines.iter().map(PseudoLine::shown).collect::<Vec<_>>(), ["int f() {", "    return 1;", "}"]);
        assert!(page.lines.iter().all(|line| line.source.is_none() && line.tokens.is_empty()));
        let annotated = PseudoLine::parse(&json!({"text": "f();", "annotated_text": "open_file();", "tokens": [[0, 1, 4, 0, 0]]})).0;
        assert_eq!(annotated.shown(), "open_file();");
        assert!(annotated.shown_tokens().is_empty());
    }

    #[test]
    fn requests_page_and_ask_for_token_evidence() {
        let mut request = Decompile::new(BinaryRef::Id(ID.to_owned()), 0x1_4000_5384);
        let arguments = request.arguments();
        assert_eq!(arguments["with_evidence"], true);
        assert_eq!(arguments["address"], "0x140005384");
        assert_eq!(arguments["binary_id"], ID);
        assert!(arguments.get("offset").is_none() && arguments.get("compact_evidence").is_none());
        let Step::Page(page) = request.read(Ok(first_page())) else { panic!("expected a page") };
        let next = request.next_page(&page).unwrap();
        assert_eq!(next.arguments()["offset"], 4);
        let mut whole = *page;
        let Step::Page(last) =
            next.clone().read(Ok(json!({"status": "partial", "decompilation": {"artifact_id": "d108"}, "lines": ["}"]})))
        else {
            panic!("expected a page")
        };
        assert!(next.next_page(&last).is_none());
        whole.append(*last).unwrap();
        assert!(whole.is_whole());
        assert_eq!(whole.lines.len(), 5);
        assert_eq!(whole.status, Status::Partial);
        assert!(whole.copy_text().ends_with("0x140);\n}\n"));
        let other = Decompilation::parse(&json!({"status": "complete", "decompilation": {"artifact_id": "other"}}));
        assert!(whole.append(other).is_err());
    }

    #[test]
    fn a_page_that_does_not_advance_fails() {
        let mut request = Decompile { offset: 4, ..Decompile::new(BinaryRef::Id(ID.to_owned()), 1) };
        assert!(matches!(request.read(Ok(json!({"status": "complete", "lines": [], "next_offset": 4}))), Step::Failed(_)));
    }

    #[test]
    fn a_budget_refusal_raises_the_budget_once_then_goes_compact() {
        let mut request = Decompile { offset: 40, max_reply_bytes: 16_384, ..Decompile::new(BinaryRef::Id(ID.to_owned()), 1) };
        let refusal = |offset: u64, required: u64| {
            CallError::Failed(json!({"status": "reply_budget_too_small", "error": "reply_budget_too_small", "rows_returned": 0,
                "retry_offset": offset, "required_bytes": required, "maximum_reply_bytes": 1_572_864}))
        };
        assert!(matches!(request.read(Err(refusal(40, 70_000))), Step::Again { after_ms: 0, .. }));
        assert_eq!(request.arguments()["max_reply_bytes"], 70_000);
        assert_eq!(request.arguments()["offset"], 40);
        // Raised once per page.
        assert!(matches!(request.read(Err(refusal(40, 90_000))), Step::Failed(_)));
        // A line larger than any reply: its text and sources still fit.
        let mut request = Decompile::new(BinaryRef::Id(ID.to_owned()), 1);
        assert!(matches!(request.read(Err(refusal(0, 4_000_000))), Step::Again { .. }));
        assert_eq!(request.evidence, Evidence::Lines);
        assert_eq!(request.arguments()["compact_evidence"], true);
        assert!(request.arguments().get("with_evidence").is_none());
        // A refusal for another offset is not followed.
        let mut request = Decompile::new(BinaryRef::Id(ID.to_owned()), 1);
        assert!(matches!(request.read(Err(refusal(40, 70_000))), Step::Failed(_)));
    }

    #[test]
    fn preparing_and_failures_are_steps() {
        let mut request = Decompile::new(BinaryRef::Id(ID.to_owned()), 1);
        assert!(matches!(
            request.read(Ok(json!({"status": "preparing", "preparing": {"stage": "function_index"}}))),
            Step::Again { preparing: Some(_), .. }
        ));
        let Step::Failed(message) =
            request.read(Err(CallError::Failed(json!({"status": "failed", "message": "worker stopped: stack overflow"}))))
        else {
            panic!("expected a failure")
        };
        assert_eq!(message, "worker stopped: stack overflow");
    }
}
