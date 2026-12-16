//! What a function's ⋯ menu reads and does (state 22): its decompilation's
//! IR, SSA and HIR documents (`read_semantic_document`), its diagnostics
//! (`read_decompilation_diagnostics`), and a new function start
//! (`define_function`).
//!
//! The documents are JSON. [`render`] turns one into readable lines: the
//! IR's blocks as instructions with their effects written as assignments
//! (`[rsp+0x10]:64 = rbx`, `if e goto 0x180001096`), anything else as an
//! indented outline whose `kind` objects read as expressions.

use base64::Engine as _;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::common::{hex, page_number, parse_address};
use super::text;
use crate::CallError;

/// The largest document read whole (the engine's own reader's bound).
pub const MAX_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Decoded bytes per page, the tool's maximum.
pub const PAGE_BYTES: usize = 64 * 1024;

/// A document stored with a decompilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Semantic {
    Ir,
    Ssa,
    Hir,
}

impl Semantic {
    pub const ALL: [Semantic; 3] = [Semantic::Ir, Semantic::Ssa, Semantic::Hir];

    /// The tool's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Semantic::Ir => "ir",
            Semantic::Ssa => "ssa",
            Semantic::Hir => "hir",
        }
    }

    /// As the menu writes it ("Show IR").
    pub fn title(self) -> &'static str {
        match self {
            Semantic::Ir => "IR",
            Semantic::Ssa => "SSA",
            Semantic::Hir => "HIR",
        }
    }

    pub fn from_name(name: &str) -> Option<Semantic> {
        Semantic::ALL.into_iter().find(|document| document.name() == name)
    }
}

/// `read_semantic_document` arguments for one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSemantic {
    pub binary_id: String,
    /// The function's entry.
    pub address: u64,
    /// The decompilation pin (`decompilation.artifact_id`).
    pub artifact_id: String,
    pub document: Semantic,
    pub offset: u64,
}

impl ReadSemantic {
    pub fn arguments(&self) -> Value {
        let mut arguments = json!({
            "binary_id": self.binary_id,
            "address": hex(self.address),
            "artifact_id": self.artifact_id,
            "document": self.document.name(),
            "limit": PAGE_BYTES,
        });
        if self.offset > 0 {
            arguments["offset"] = json!(self.offset);
        }
        arguments
    }
}

/// Whether a failed read means the pin has no such document (some pins
/// store no HIR), rather than a failure.
pub fn is_absent(error: &CallError) -> bool {
    let message = match error {
        CallError::Failed(document) => document["message"].as_str().unwrap_or_default().to_owned(),
        CallError::Rejected(message) => message.clone(),
        CallError::Disconnected | CallError::Malformed(_) => return false,
    };
    let message = message.to_ascii_lowercase();
    message.contains("has no") && message.contains("document") || message.contains("unknown variant")
}

/// One page of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticPage {
    pub document_bytes: u64,
    pub sha256: String,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub data: Vec<u8>,
}

impl SemanticPage {
    pub fn parse(reply: &Value) -> Result<SemanticPage, String> {
        let document_bytes = reply["document_bytes"].as_u64().ok_or("The reply has no document size.")?;
        let data = base64::engine::general_purpose::STANDARD
            .decode(reply["data_base64"].as_str().ok_or("The reply has no document bytes.")?)
            .map_err(|_| "The document's bytes are not base64.".to_owned())?;
        if reply["page_bytes"].as_u64().is_some_and(|bytes| bytes != data.len() as u64) {
            return Err("The page's size and its bytes differ.".to_owned());
        }
        Ok(SemanticPage {
            document_bytes,
            sha256: reply["document_sha256"].as_str().unwrap_or_default().to_ascii_lowercase(),
            offset: reply["offset"].as_u64().unwrap_or(0),
            next_offset: reply["next_offset"].as_u64(),
            data,
        })
    }
}

/// A document's pages joined, checked against its size and digest.
#[derive(Debug, Clone, Default)]
pub struct Pages {
    bytes: Vec<u8>,
    total: u64,
    sha256: String,
    next: Option<u64>,
}

impl Pages {
    /// Add `page`; the offset to read next, or none once it is whole.
    pub fn push(&mut self, page: SemanticPage) -> Result<Option<u64>, String> {
        if self.bytes.is_empty() && self.total == 0 {
            if page.document_bytes > MAX_DOCUMENT_BYTES {
                return Err(format!("The document is {} MB, more than Dove reads.", page.document_bytes.div_ceil(1024 * 1024)));
            }
            self.total = page.document_bytes;
            self.sha256 = page.sha256.clone();
        } else if page.document_bytes != self.total || page.sha256 != self.sha256 {
            return Err("The document changed while its pages loaded.".to_owned());
        }
        if page.offset != self.bytes.len() as u64 {
            return Err(format!("The page at byte {} came out of order.", page.offset));
        }
        self.bytes.extend_from_slice(&page.data);
        if self.bytes.len() as u64 > self.total {
            return Err("The document is longer than it said.".to_owned());
        }
        self.next = page.next_offset.filter(|next| *next == self.bytes.len() as u64 && *next < self.total);
        if page.next_offset.is_some() && self.next.is_none() {
            return Err("The document's pages did not advance.".to_owned());
        }
        Ok(self.next)
    }

    /// The whole document, parsed.
    pub fn finish(self) -> Result<Value, String> {
        if self.bytes.len() as u64 != self.total {
            return Err("The document ended early.".to_owned());
        }
        if !self.sha256.is_empty() {
            let digest: String = Sha256::digest(&self.bytes).iter().map(|byte| format!("{byte:02x}")).collect();
            if digest != self.sha256 {
                return Err("The document's bytes don't match its digest.".to_owned());
            }
        }
        serde_json::from_slice(&self.bytes).map_err(|error| format!("The document is not JSON: {error}."))
    }
}

/// Lines longer than this are cut.
const WIDTH: usize = 160;

/// `document` as readable lines.
pub fn render(document: &Value) -> Vec<String> {
    let near = document["entry"].as_u64().filter(|entry| *entry >= 0x1_0000);
    let printer = Printer { near };
    let mut out = Vec::new();
    match document.get("blocks").and_then(Value::as_array) {
        Some(blocks) if blocks.iter().all(|block| block.get("instructions").is_some()) => printer.ir(document, blocks, &mut out),
        _ => printer.outline(None, document, 0, &mut out),
    }
    out.into_iter().map(|line| text::line(&line)).collect()
}

struct Printer {
    /// The function's entry: numbers near it are addresses, in hex.
    near: Option<u64>,
}

/// An operator's symbol (`binary` and `flags`' `op`).
fn symbol(op: &str) -> Option<&'static str> {
    Some(match op {
        "add" => "+",
        "subtract" | "sub" => "-",
        "multiply" | "mul" => "*",
        "and" => "&",
        "or" => "|",
        "xor" => "^",
        "shift_left" | "shl" => "<<",
        "shift_right" | "logical_shift_right" | "shr" => ">>",
        "arithmetic_shift_right" | "sar" => ">>>",
        "equal" | "eq" => "==",
        "not_equal" | "ne" => "!=",
        _ => return None,
    })
}

/// A number: below ten in decimal, else hex; negative when `bits` says its
/// top bit is the sign.
fn number(value: u64, bits: Option<u64>) -> String {
    let negative = match bits {
        Some(bits @ 1..=64) => value >> (bits - 1) & 1 == 1,
        _ => false,
    };
    if negative {
        let bits = bits.unwrap_or(64);
        let mask = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
        let magnitude = (!value & mask).wrapping_add(1) & mask;
        return format!("-{}", small(magnitude));
    }
    small(value)
}

fn small(value: u64) -> String {
    if value < 10 { value.to_string() } else { hex(value) }
}

fn signed(value: i64) -> String {
    if value < 0 { format!("-{}", small(value.unsigned_abs())) } else { small(value as u64) }
}

impl Printer {
    fn ir(&self, document: &Value, blocks: &[Value], out: &mut Vec<String>) {
        let mut head = Vec::new();
        head.extend(document["entry"].as_u64().map(|entry| format!("entry {}", hex(entry))));
        head.extend(document["status"].as_str().map(str::to_owned));
        head.extend(document["boundary_confidence"].as_str().map(|confidence| format!("boundary {confidence}")));
        out.push(format!("// IR \u{b7} {}", head.join(" \u{b7} ")));
        let counts: Vec<String> = ["exact", "partial", "opaque"]
            .iter()
            .filter_map(|kind| Some(format!("{} {kind}", document[format!("{kind}_count")].as_u64()?)))
            .collect();
        if !counts.is_empty() {
            out.push(format!("// {} instructions", counts.join(", ")));
        }
        for block in blocks {
            out.push(String::new());
            let start = block["start"].as_u64().map_or_else(|| "?".to_owned(), hex);
            let successors: Vec<String> = block["successors"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(hex).collect();
            out.push(match successors.is_empty() {
                true => format!("block {start}"),
                false => format!("block {start}  \u{2192} {}", successors.join(", ")),
            });
            for instruction in block["instructions"].as_array().into_iter().flatten() {
                let address = instruction["address"].as_u64().map_or_else(|| "?".to_owned(), hex);
                let bytes = instruction["bytes"].as_str().unwrap_or_default();
                let status = instruction["status"].as_str().filter(|status| *status != "exact");
                let lead = format!("  {address}  {bytes:<20}");
                let mut effects: Vec<String> =
                    instruction["effects"].as_array().into_iter().flatten().map(|effect| self.expr(effect)).collect();
                if let Some(import) = instruction.get("pe_import").filter(|import| !import.is_null()) {
                    let target = &import["target"];
                    effects.push(match (target["name"]["text"].as_str(), target["library"]["text"].as_str()) {
                        (Some(name), Some(library)) => format!("import {name} ({library})"),
                        (Some(name), None) => format!("import {name}"),
                        _ => format!("import {}", self.inline(import)),
                    });
                }
                if effects.is_empty() {
                    effects.push(String::new());
                }
                for (ix, effect) in effects.iter().enumerate() {
                    let lead = if ix == 0 { lead.clone() } else { " ".repeat(lead.chars().count()) };
                    let note = match (ix, status) {
                        (0, Some(status)) => format!("  // {status}"),
                        _ => String::new(),
                    };
                    out.push(cut(format!("{lead}{effect}{note}").trim_end().to_owned()));
                }
            }
        }
        if let Some(coverage) = document["lift_coverage"].as_array().filter(|rows| !rows.is_empty()) {
            out.push(String::new());
            out.push("// lifted, by mnemonic: exact / partial / opaque".to_owned());
            for row in coverage {
                let count = |key: &str| row[key].as_u64().unwrap_or(0);
                out.push(format!(
                    "//   {:<12} {} / {} / {}",
                    row["mnemonic"].as_str().unwrap_or("?"),
                    count("exact"),
                    count("partial"),
                    count("opaque")
                ));
            }
        }
    }

    /// An indented outline of `value` under `key`.
    fn outline(&self, key: Option<&str>, value: &Value, depth: usize, out: &mut Vec<String>) {
        let indent = "  ".repeat(depth);
        let label = key.map_or_else(String::new, |key| format!("{key}: "));
        let inline = self.inline(value);
        let fits = indent.len() + label.len() + inline.len() <= WIDTH;
        match value {
            Value::Object(fields) if !(fits && (fields.contains_key("kind") || fields.len() <= 4)) && !fields.is_empty() => {
                let fields: Vec<(&String, &Value)> = fields.iter().filter(|(_, value)| !value.is_null()).collect();
                let depth = match key {
                    Some(key) => {
                        out.push(format!("{indent}{key}:"));
                        depth + 1
                    }
                    None => depth,
                };
                for (key, value) in fields {
                    self.outline(Some(key), value, depth, out);
                }
            }
            Value::Array(items) if !fits && !items.is_empty() => {
                out.push(format!("{indent}{}", key.map_or_else(|| "-".to_owned(), |key| format!("{key}:"))));
                for item in items {
                    let mut lines = Vec::new();
                    self.outline(None, item, depth + 2, &mut lines);
                    // The item's first line carries the dash.
                    if let Some(first) = lines.first_mut() {
                        let body = first.trim_start().to_owned();
                        *first = format!("{indent}  - {body}");
                    }
                    out.extend(lines);
                }
            }
            _ => out.push(cut(format!("{indent}{label}{inline}"))),
        }
    }

    /// `value` on one line.
    fn inline(&self, value: &Value) -> String {
        match value {
            Value::Null => "null".to_owned(),
            Value::Bool(value) => value.to_string(),
            Value::Number(number) => match (number.as_u64(), number.as_i64()) {
                (Some(value), _) => self.plain(value),
                (None, Some(value)) => signed(value),
                _ => number.to_string(),
            },
            Value::String(text) => text.clone(),
            Value::Array(items) => format!("[{}]", items.iter().map(|item| self.inline(item)).collect::<Vec<_>>().join(", ")),
            Value::Object(fields) if fields.get("kind").is_some_and(Value::is_string) => self.expr(value),
            Value::Object(fields) => {
                let fields: Vec<String> = fields
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| format!("{key}: {}", self.inline(value)))
                    .collect();
                format!("{{{}}}", fields.join(", "))
            }
        }
    }

    /// A count or an address: hex when it lies near the function.
    fn plain(&self, value: u64) -> String {
        match self.near {
            Some(entry) if value.abs_diff(entry) < 0x1000_0000 => hex(value),
            _ => value.to_string(),
        }
    }

    /// A nested operand: a sum in parentheses.
    fn operand(&self, value: &Value) -> String {
        let shown = self.expr(value);
        match value["kind"].as_str() {
            Some("binary" | "select") => format!("({shown})"),
            _ => shown,
        }
    }

    /// A `kind` object as an expression or a statement.
    fn expr(&self, value: &Value) -> String {
        let Some(fields) = value.as_object() else { return self.inline(value) };
        let Some(kind) = fields.get("kind").and_then(Value::as_str) else { return self.inline(value) };
        let bits = fields.get("bits").and_then(Value::as_u64);
        match kind {
            "read" => self.expr(&value["location"]),
            "register" => register(&value["slice"]).unwrap_or_else(|| self.generic(kind, fields)),
            "memory" => format!("{}{}", self.address(&value["address"]), bits.map_or_else(String::new, |bits| format!(":{bits}"))),
            "constant" => match value["value"].as_u64() {
                Some(constant) if self.near.is_some_and(|entry| constant.abs_diff(entry) < 0x1000_0000) => hex(constant),
                Some(constant) => number(constant, bits),
                None => self.inline(&value["value"]),
            },
            "binary" => {
                let op = value["op"].as_str().unwrap_or("?");
                let (left, right) = (self.operand(&value["left"]), self.operand(&value["right"]));
                match symbol(op) {
                    Some(symbol) => format!("{left} {symbol} {right}"),
                    None => format!("{op}({left}, {right})"),
                }
            }
            "unary" => format!("{}({})", value["op"].as_str().unwrap_or("?"), self.expr(&value["value"])),
            // An effective address itself, not what it holds (`lea`).
            "address" if value["address"].is_object() => format!("&{}", self.address(&value["address"])),
            "write" => format!("{} = {}", self.expr(&value["destination"]), self.expr(&value["value"])),
            "flags" => {
                let op = value["op"].as_str().unwrap_or("?");
                let (left, right) = (self.operand(&value["left"]), self.operand(&value["right"]));
                match symbol(op) {
                    Some(symbol) => format!("flags = {left} {symbol} {right}"),
                    None => format!("flags = {op}({left}, {right})"),
                }
            }
            "select" => format!(
                "{} ? {} : {}",
                self.condition(&value["condition"]),
                self.operand(&value["when_true"]),
                self.operand(&value["when_false"])
            ),
            "branch" => match fields.get("condition").filter(|condition| !condition.is_null()) {
                Some(condition) => format!("if {} goto {}", self.condition(condition), self.expr(&value["target"])),
                None => format!("goto {}", self.expr(&value["target"])),
            },
            "jump" => format!("goto {}", self.expr(&value["target"])),
            "direct" => value["address"].as_u64().map_or_else(|| self.generic(kind, fields), hex),
            "indirect" => self.expr(&value["value"]),
            "call" | "abi_call" => {
                let convention = value["convention"].as_str().map_or_else(String::new, |convention| format!("  // {convention}"));
                format!("call {}{convention}", self.expr(&value["target"]))
            }
            "return" => match value["stack_pop_bytes"].as_u64() {
                Some(pop) if pop > 0 => format!("return, pop {}", small(pop)),
                _ => "return".to_owned(),
            },
            "nop" => "nop".to_owned(),
            "x86" | "aarch64" | "arm32" => match fields.get("code").and_then(Value::as_str) {
                Some(code) if fields.len() <= 2 => code.to_owned(),
                _ => self.generic(kind, fields),
            },
            _ => self.generic(kind, fields),
        }
    }

    /// A branch or select condition: a condition code as written (`e`,
    /// `b`), anything else as an expression.
    fn condition(&self, value: &Value) -> String {
        match value {
            Value::String(code) => code.clone(),
            _ => self.expr(value),
        }
    }

    /// `kind(field: value, …)`, for kinds without a form of their own.
    fn generic(&self, kind: &str, fields: &Map<String, Value>) -> String {
        let args: Vec<String> = fields
            .iter()
            .filter(|(key, value)| *key != "kind" && !value.is_null())
            .map(|(key, value)| format!("{key}: {}", if value.get("kind").is_some() { self.expr(value) } else { self.inline(value) }))
            .collect();
        format!("{kind}({})", args.join(", "))
    }

    /// An effective address: `[base+index*scale+disp]`, or the absolute
    /// address.
    fn address(&self, address: &Value) -> String {
        if let Some(absolute) = address["absolute"].as_u64() {
            return format!("[{}]", hex(absolute));
        }
        if address.get("kind").is_some() {
            return format!("[{}]", self.expr(address));
        }
        let mut out = String::new();
        if let Some(segment) = address["segment"].as_str() {
            out.push_str(segment);
            out.push(':');
        }
        out.push('[');
        let mut any = false;
        if let Some(base) = register(&address["base"]) {
            out.push_str(&base);
            any = true;
        }
        if let Some(index) = register(&address["index"]) {
            if any {
                out.push('+');
            }
            out.push_str(&index);
            if let Some(scale) = address["scale"].as_u64().filter(|scale| *scale != 1) {
                out.push_str(&format!("*{scale}"));
            }
            any = true;
        }
        let displacement = address["displacement"].as_i64().unwrap_or(0);
        match (any, displacement) {
            (true, 0) => {}
            (true, value) if value < 0 => out.push_str(&signed(value)),
            (true, value) => out.push_str(&format!("+{}", small(value as u64))),
            (false, value) => out.push_str(&signed(value)),
        }
        out.push(']');
        out
    }
}

/// A register slice: `rax`, `rax:32` for its low 32 bits, `rax[8:16]`
/// for bits 8 to 15.
fn register(slice: &Value) -> Option<String> {
    let root = slice["root"].as_str()?;
    let low = slice["low_bit"].as_u64().unwrap_or(0);
    let bits = slice["bits"].as_u64();
    Some(match (low, bits) {
        (0, None | Some(64)) => root.to_owned(),
        (0, Some(bits)) => format!("{root}:{bits}"),
        (low, Some(bits)) => format!("{root}[{low}:{}]", low + bits),
        (low, None) => format!("{root}[{low}:]"),
    })
}

fn cut(line: String) -> String {
    if line.chars().count() <= text::LINE_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(text::LINE_CHARS - 1).collect();
    cut.push('\u{2026}');
    cut
}

/// `read_decompilation_diagnostics` arguments.
pub fn diagnostics_arguments(binary_id: &str, address: u64, artifact_id: &str, offset: usize) -> Value {
    let mut arguments = json!({"binary_id": binary_id, "address": hex(address), "artifact_id": artifact_id, "limit": 128});
    if offset > 0 {
        arguments["offset"] = json!(offset);
    }
    arguments
}

/// Something the decompiler could not work out, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unknown {
    pub address: Option<u64>,
    pub reason: String,
}

/// A page of diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// "Diagnostics N".
    pub count: usize,
    /// Unknowns past the engine's limit, counted but not listed.
    pub omitted: usize,
    pub unknowns: Vec<Unknown>,
    pub next_offset: Option<usize>,
}

impl Diagnostics {
    pub fn parse(reply: &Value) -> Diagnostics {
        let unknowns: Vec<Unknown> = reply["unknowns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| Unknown {
                address: parse_address(&row["address"]),
                reason: text::label(row["reason"].as_str().unwrap_or("unknown")),
            })
            .collect();
        Diagnostics {
            count: page_number(&reply["unknown_count"]).unwrap_or(unknowns.len()),
            omitted: page_number(&reply["omitted_unknowns"]).unwrap_or(0),
            unknowns,
            next_offset: page_number(&reply["next_offset"]),
        }
    }

    /// Add the next page.
    pub fn append(&mut self, page: Diagnostics) {
        self.unknowns.extend(page.unknowns);
        self.next_offset = page.next_offset;
    }
}

/// How many diagnostics a `decompile` reply counts
/// (`decompilation.unknown_count`), for the menu's "Diagnostics N".
pub fn diagnostic_count(decompile_reply: &Value) -> Option<usize> {
    page_number(&decompile_reply["decompilation"]["unknown_count"])
}

/// `define_function` arguments: one start at `address`, stated by the user.
pub fn define_arguments(binary_id: &str, address: u64) -> Value {
    json!({"binary_id": binary_id, "functions": [hex(address)], "by": "user"})
}

/// What `define_function` did with the start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Defined {
    /// A new function starts there.
    New,
    /// One already started there.
    Already,
    /// The engine refused it, saying why ("… is inside the instruction at
    /// 0x180001000 …").
    Refused(String),
    Failed(String),
}

impl Defined {
    pub fn read(reply: &Result<Value, CallError>) -> Defined {
        let refused = |document: &Value| {
            document["refused"].as_array().and_then(|rows| rows.first()).and_then(|row| row["reason"].as_str()).map(text::label)
        };
        match reply {
            Ok(reply) => match reply["functions"].as_array().and_then(|rows| rows.first()) {
                Some(row) if row.get("already_indexed").is_some_and(|already| !already.is_null()) => {
                    match row["already_indexed"]["start"].as_str().and_then(|start| parse_address(&json!(start))) {
                        Some(start) if row["address"].as_str().and_then(|at| parse_address(&json!(at))) != Some(start) => Defined::New,
                        _ => Defined::Already,
                    }
                }
                Some(_) => Defined::New,
                None => match refused(reply) {
                    Some(reason) => Defined::Refused(reason),
                    None => Defined::Failed(text::label(reply["message"].as_str().unwrap_or("The engine defined nothing."))),
                },
            },
            Err(CallError::Failed(document)) => match refused(document) {
                Some(reason) => Defined::Refused(reason),
                None => Defined::Failed(text::label(document["message"].as_str().unwrap_or("The engine refused it."))),
            },
            Err(error) => Defined::Failed(text::label(&error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // switch-O0.dll (tests/fixtures/README.md).
    const ID: &str = "8110a9981c1bec42bd086ebd2a20cdf540735294ff9afbc0491dbb2c0e62d8f4";

    fn ir() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ir-switch-adjust.json")).unwrap()
    }

    fn page(bytes: &[u8], offset: u64, total: u64, next: Option<u64>, sha: &str) -> Value {
        json!({
            "document": "ir", "document_bytes": total, "document_sha256": sha, "offset": offset,
            "page_bytes": bytes.len(), "next_offset": next,
            "data_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn arguments_name_the_pin_and_the_document() {
        let read =
            ReadSemantic { binary_id: ID.into(), address: 0x1_8000_1000, artifact_id: "5b3b".into(), document: Semantic::Hir, offset: 0 };
        assert_eq!(
            read.arguments(),
            json!({"binary_id": ID, "address": "0x180001000", "artifact_id": "5b3b", "document": "hir", "limit": 65536})
        );
        assert_eq!(ReadSemantic { offset: 65536, ..read }.arguments()["offset"], 65536);
        assert_eq!(Semantic::from_name("ssa"), Some(Semantic::Ssa));
        assert_eq!(Semantic::Ssa.title(), "SSA");
    }

    #[test]
    fn pages_join_and_are_checked() {
        let whole = br#"{"entry": 1, "x": [1, 2, 3]}"#;
        let digest = sha(whole);
        let mut pages = Pages::default();
        let first = SemanticPage::parse(&page(&whole[..10], 0, whole.len() as u64, Some(10), &digest)).unwrap();
        assert_eq!(pages.push(first).unwrap(), Some(10));
        let second = SemanticPage::parse(&page(&whole[10..], 10, whole.len() as u64, None, &digest)).unwrap();
        assert_eq!(pages.push(second).unwrap(), None);
        assert_eq!(pages.finish().unwrap()["x"][2], 3);

        // A wrong digest, a page out of order, a size past the bound.
        let mut pages = Pages::default();
        pages.push(SemanticPage::parse(&page(whole, 0, whole.len() as u64, None, &sha(b"other"))).unwrap()).unwrap();
        assert!(pages.finish().is_err());
        let mut pages = Pages::default();
        assert!(pages.push(SemanticPage::parse(&page(&whole[10..], 10, whole.len() as u64, None, &digest)).unwrap()).is_err());
        let mut pages = Pages::default();
        assert!(pages.push(SemanticPage::parse(&page(b"{}", 0, MAX_DOCUMENT_BYTES + 1, Some(2), "")).unwrap()).is_err());
        // The page's stated size must match its bytes.
        let mut lying = page(whole, 0, whole.len() as u64, None, &digest);
        lying["page_bytes"] = json!(3);
        assert!(SemanticPage::parse(&lying).is_err());
    }

    #[test]
    fn a_missing_hir_is_absent_not_failed() {
        let missing = CallError::Failed(json!({"status": "failed", "message": "this decompilation artifact has no HIR document"}));
        assert!(is_absent(&missing));
        assert!(!is_absent(&CallError::Failed(json!({"status": "failed", "message": "worker exited"}))));
        assert!(!is_absent(&CallError::Disconnected));
    }

    #[test]
    fn adjust_samples_ir_reads_as_blocks_of_assignments() {
        let lines = render(&ir());
        assert_eq!(lines[0], "// IR \u{b7} entry 0x180001000 \u{b7} complete \u{b7} boundary verified");
        assert_eq!(lines[1], "// 49 exact, 0 partial, 0 opaque instructions");
        assert_eq!(lines[3], "block 0x180001000  \u{2192} 0x180001096, 0x18000101e");
        assert_eq!(lines[4], "  0x180001000  4883ec18            rsp = rsp - 0x18");
        let body = lines.join("\n");
        for expected in ["flags = rsp - 0x18", "[rsp+0x10]:32 = rcx:32", "rax:32 = rax:32 & 7", "goto rax", "return"] {
            assert!(body.contains(expected), "{expected:?} is not in\n{body}");
        }
        // Every effect reads as code, never as a raw object.
        assert!(!body.contains("{\""), "{body}");
    }

    #[test]
    fn calls_imports_and_effective_addresses() {
        // Hand-written, in the engine's shape: a `lea`, and a call through
        // an import slot.
        let slice = |root: &str, bits: u64| json!({"root": root, "low_bit": 0, "bits": bits});
        let doc = json!({"entry": 0x1_8000_1000u64, "status": "partial", "blocks": [{"start": 0x1_8000_1000u64, "successors": [], "instructions": [
            {"address": 0x1_8000_1000u64, "bytes": "458d4101", "status": "exact", "effects": [{"kind": "write",
                "destination": {"kind": "register", "slice": slice("r8", 32)},
                "value": {"kind": "address", "address": {"base": slice("r9", 64), "index": null, "scale": 1, "displacement": 1, "absolute": null}, "bits": 32}}]},
            {"address": 0x1_8000_1004u64, "bytes": "ff15f60f0000", "status": "partial",
                "effects": [{"kind": "abi_call", "convention": "microsoft_x64", "target": {"kind": "indirect", "value": {"kind": "read",
                    "location": {"kind": "memory", "address": {"base": null, "index": null, "scale": 1, "displacement": 0, "absolute": 0x1_8000_2000u64}, "bits": 64}}}}],
                "pe_import": {"target": {"name": {"text": "CreateFileW"}, "library": {"text": "kernel32.dll"}}}},
        ]}]});
        let body = render(&doc).join("\n");
        for expected in ["r8:32 = &[r9+1]", "call [0x180002000]:64  // microsoft_x64  // partial", "import CreateFileW (kernel32.dll)"] {
            assert!(body.contains(expected), "{expected:?} is not in\n{body}");
        }
    }

    #[test]
    fn other_documents_read_as_an_outline() {
        let doc = json!({
            "schema_version": 9, "entry": 0x1_8000_1000u64, "status": "complete",
            "summary": {"convention": "microsoft_x64", "params": [{"place": {"register": 10}, "name": "rcx", "confidence": "medium"}]},
            "calls": [{"address": 0x1_8000_105cu64, "kind": "import", "name": "CreateFileW", "arguments": 7}],
            "instructions": [[0x1_8000_1000u64, 5, 7]],
            "value": {"kind": "binary", "op": "add", "left": {"kind": "constant", "value": 1, "bits": 32}, "right": {"kind": "constant", "value": 4294967295u64, "bits": 32}, "bits": 32},
        });
        let body = render(&doc).join("\n");
        assert!(body.contains("entry: 0x180001000"), "{body}");
        assert!(body.contains("schema_version: 9"), "small numbers stay decimal: {body}");
        assert!(body.contains("params: [{place: {register: 10}, name: rcx, confidence: medium}]") || body.contains("name: rcx"), "{body}");
        // Fields keep the document's order when serde_json's `preserve_order`
        // is on (another workspace crate turns it on, so the app has it) and
        // are sorted by key when this crate builds alone.
        assert!(
            body.contains("import(address: 0x18000105c, name: CreateFileW, arguments: 7)")
                || body.contains("import(address: 0x18000105c, arguments: 7, name: CreateFileW)"),
            "{body}"
        );
        assert!(body.contains("[0x180001000, 5, 7]"), "{body}");
        assert!(body.contains("value: 1 + -1"), "a 32-bit all-ones constant is -1: {body}");
    }

    #[test]
    fn a_kind_that_is_not_a_word_reads_as_fields() {
        // The SSA document's shapes: an assumption whose kind is an object
        // (this once recursed without end), and a call row of kind address.
        let doc = json!({
            "entry": 0x1_8000_1000u64,
            "assumptions": [{"id": 0, "kind": {"call_abi": {"convention": "microsoft_x64"}}}],
            "calls": [{"address": 0x1_8000_1030u64, "kind": "address", "name": "sub_180001060", "target": 0x1_8000_1060u64, "arguments": 2}],
        });
        let body = render(&doc).join("\n");
        assert!(body.contains("{id: 0, kind: {call_abi: {convention: microsoft_x64}}}"), "{body}");
        assert!(body.contains("address(address: 0x180001030"), "{body}");
        assert!(body.contains("name: sub_180001060"), "{body}");
    }

    #[test]
    fn registers_addresses_and_numbers() {
        assert_eq!(register(&json!({"root": "rax", "low_bit": 0, "bits": 64})).unwrap(), "rax");
        assert_eq!(register(&json!({"root": "rax", "low_bit": 0, "bits": 32})).unwrap(), "rax:32");
        assert_eq!(register(&json!({"root": "rax", "low_bit": 8, "bits": 8})).unwrap(), "rax[8:16]");
        let printer = Printer { near: None };
        let address = json!({"segment": "gs", "base": {"root": "rbp", "low_bit": 0, "bits": 64}, "index": {"root": "rcx", "low_bit": 0, "bits": 64}, "scale": 8, "displacement": -16, "absolute": null});
        assert_eq!(printer.address(&address), "gs:[rbp+rcx*8-0x10]");
        assert_eq!(number(0xff, Some(8)), "-1");
        assert_eq!(number(0x7f, Some(8)), "0x7f");
        assert_eq!(number(5, Some(64)), "5");
        assert_eq!(number(u64::MAX, Some(64)), "-1");
    }

    #[test]
    fn diagnostics_count_and_list() {
        let page = Diagnostics::parse(&json!({
            "unknown_count": 3, "omitted_unknowns": 1, "next_offset": 2,
            "unknowns": [{"address": "0x180001030", "reason": "indirect jump may continue outside its inferred destinations"}, {"address": null, "reason": "stack \u{202e}depth"}],
        }));
        assert_eq!(page.count, 3);
        assert_eq!(page.omitted, 1);
        assert_eq!(
            page.unknowns[0],
            Unknown { address: Some(0x1_8000_1030), reason: "indirect jump may continue outside its inferred destinations".into() }
        );
        assert_eq!(page.unknowns[1].address, None);
        assert!(!page.unknowns[1].reason.contains('\u{202e}'), "the binary's text is escaped");
        assert_eq!(page.next_offset, Some(2));
        assert_eq!(diagnostic_count(&json!({"decompilation": {"unknown_count": 2}})), Some(2));
        assert_eq!(diagnostic_count(&json!({"decompilation": {}})), None);
    }

    #[test]
    fn defining_a_function_reports_what_the_engine_did() {
        assert_eq!(define_arguments(ID, 0x1_8000_1000), json!({"binary_id": ID, "functions": ["0x180001000"], "by": "user"}));
        // switch-O0.dll's replies.
        let inside = CallError::Failed(json!({
            "status": "failed", "defined": 0, "message": "No start was defined: every entry was refused. Each refused entry says why.",
            "refused": [{"address": "0x180001002", "index": 0, "reason": "0x180001002 is inside the instruction at 0x180001000 of the function at 0x180001000"}],
        }));
        assert_eq!(
            Defined::read(&Err(inside)),
            Defined::Refused("0x180001002 is inside the instruction at 0x180001000 of the function at 0x180001000".into())
        );
        let existing = json!({"status": "applied", "defined": 1, "functions": [{"address": "0x180001000", "index": 0, "outcome": "defined",
            "already_indexed": {"confidence": "symbol_table", "end": "0x1800010aa", "extent": "declared", "start": "0x180001000"}}]});
        assert_eq!(Defined::read(&Ok(existing)), Defined::Already);
        let new = json!({"status": "applied", "defined": 1, "functions": [{"address": "0x1800010b0", "index": 0, "outcome": "defined"}]});
        assert_eq!(Defined::read(&Ok(new)), Defined::New);
        assert!(matches!(Defined::read(&Err(CallError::Disconnected)), Defined::Failed(_)));
    }
}
