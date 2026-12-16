//! The emulator: run one function with arguments (`emulate_function`), or
//! until an instruction is reached (`emulate_until`), on the engine's own
//! model of the code, never the host processor. A request is an
//! [`EmulateRequest`]; a reply becomes a [`Run`]: why it stopped, what it
//! returned, the calls it made, the memory it wrote, and which of the
//! entry function's instructions ran ([`Run::ran`]), from the engine's
//! `coverage` (every instruction of the entry's own frame, with counts) or,
//! without it, from the `trace` of the last instructions.
//!
//! Every value is inferred: the engine says so in `inferred`, and the views
//! repeat it.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::common::{BinaryRef, PREPARE_BUDGET_MS, Preparing, Status, hex, parse_address, partial_reasons, reply_message, string_list};
use super::text;

/// Instructions the trace keeps: the most the tool accepts.
pub const TRACE: usize = 256;
/// The engine's instruction limit when none is given.
pub const DEFAULT_MAX_INSTRUCTIONS: u64 = 1_000_000;
/// The most instructions a run may be given.
pub const MAX_INSTRUCTIONS: u64 = 50_000_000;
/// The most arguments a run takes.
pub const MAX_ARGS: usize = 16;
/// The largest argument buffer.
pub const MAX_BUFFER: usize = 1 << 20;
/// Written ranges per reply (the most the tool accepts).
const RANGES_PAGE: usize = 64;

/// How an argument is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArgKind {
    /// An integer in the argument's register.
    Number,
    /// Bytes in emulator memory, passed as a pointer.
    Bytes,
    /// UTF-8 text and a NUL, passed as a pointer.
    Text,
    /// UTF-16LE text and a NUL, passed as a pointer.
    WideText,
    /// Zero bytes for the function to write, passed as a pointer.
    Buffer,
}

impl ArgKind {
    pub const ALL: [ArgKind; 5] = [ArgKind::Number, ArgKind::Bytes, ArgKind::Text, ArgKind::WideText, ArgKind::Buffer];

    pub fn label(self) -> &'static str {
        match self {
            ArgKind::Number => "Number",
            ArgKind::Bytes => "Bytes",
            ArgKind::Text => "Text",
            ArgKind::WideText => "UTF-16 text",
            ArgKind::Buffer => "Buffer",
        }
    }

    /// The value typed into an argument's field, read as this kind.
    pub fn parse(self, input: &str) -> Result<ArgValue, String> {
        let trimmed = input.trim();
        match self {
            ArgKind::Number => parse_number(trimmed).map(ArgValue::Number).ok_or_else(|| "Type a number: 8, -1 or 0x7f.".to_owned()),
            ArgKind::Bytes => {
                let bytes = parse_hex(trimmed).ok_or_else(|| "Type bytes in hexadecimal: 68 65 6c.".to_owned())?;
                if bytes.is_empty() {
                    return Err("Type at least one byte.".to_owned());
                }
                within_buffer(bytes.len())?;
                Ok(ArgValue::Bytes(bytes))
            }
            ArgKind::Text => {
                within_buffer(input.len() + 1)?;
                Ok(ArgValue::Text(input.to_owned()))
            }
            ArgKind::WideText => {
                within_buffer(2 * (input.encode_utf16().count() + 1))?;
                Ok(ArgValue::WideText(input.to_owned()))
            }
            ArgKind::Buffer => {
                let size = parse_number(trimmed).filter(|size| (1..=MAX_BUFFER as u64).contains(size));
                size.map(|size| ArgValue::Buffer(size as usize)).ok_or_else(|| "Type a size from 1 to 1048576 bytes.".to_owned())
            }
        }
    }
}

fn within_buffer(len: usize) -> Result<(), String> {
    if len > MAX_BUFFER { Err("At most 1 MiB.".to_owned()) } else { Ok(()) }
}

/// `8`, `-1`, `0x7f`: an integer as a register holds it (negative numbers
/// in two's complement).
pub fn parse_number(text: &str) -> Option<u64> {
    let text = text.trim().replace('_', "");
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let magnitude = match digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok()?,
        None => digits.parse::<u64>().ok()?,
    };
    if negative {
        // -0x8000000000000000 is the lowest.
        (magnitude <= 1 << 63).then(|| magnitude.wrapping_neg())
    } else {
        Some(magnitude)
    }
}

/// Hexadecimal bytes, spaced or not.
pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    digits.chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect()
}

/// Bytes as the field shows them: `68 65 6c`.
pub fn spaced_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(" ")
}

/// One argument's value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ArgValue {
    Number(u64),
    Bytes(Vec<u8>),
    Text(String),
    WideText(String),
    Buffer(usize),
}

impl ArgValue {
    pub fn kind(&self) -> ArgKind {
        match self {
            ArgValue::Number(_) => ArgKind::Number,
            ArgValue::Bytes(_) => ArgKind::Bytes,
            ArgValue::Text(_) => ArgKind::Text,
            ArgValue::WideText(_) => ArgKind::WideText,
            ArgValue::Buffer(_) => ArgKind::Buffer,
        }
    }

    /// The `args` entry: an integer, or `hex:`, `str:`, `wstr:`, `buf:N`.
    pub fn wire(&self) -> Value {
        match self {
            ArgValue::Number(value) => json!(value),
            ArgValue::Bytes(bytes) => json!(format!("hex:{}", bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>())),
            ArgValue::Text(text) => json!(format!("str:{text}")),
            ArgValue::WideText(text) => json!(format!("wstr:{text}")),
            ArgValue::Buffer(size) => json!(format!("buf:{size}")),
        }
    }

    /// The field's text for this value.
    pub fn field(&self) -> String {
        match self {
            ArgValue::Number(value) => signed_or_hex(*value),
            ArgValue::Bytes(bytes) => spaced_hex(bytes),
            ArgValue::Text(text) | ArgValue::WideText(text) => text.clone(),
            ArgValue::Buffer(size) => size.to_string(),
        }
    }

    /// What a pointer argument holds, in words: `"hello é" as UTF-8`,
    /// `3 bytes`, `16 zero bytes`; none for a number.
    pub fn preview(&self) -> Option<String> {
        match self {
            ArgValue::Number(_) => None,
            ArgValue::Bytes(bytes) => Some(match std::str::from_utf8(bytes).ok().filter(|text| readable(text)) {
                Some(text) => format!("\"{}\" as UTF-8", text::label(text)),
                None => plural(bytes.len(), "byte"),
            }),
            ArgValue::Text(text) => Some(format!("\"{}\" as UTF-8", text::label(text))),
            ArgValue::WideText(text) => Some(format!("\"{}\" as UTF-16", text::label(text))),
            ArgValue::Buffer(size) => Some(format!("{} zero {}", size, if *size == 1 { "byte" } else { "bytes" })),
        }
    }
}

/// Text a person would call text: no controls but tabs and line breaks.
fn readable(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 { format!("1 {noun}") } else { format!("{count} {noun}s") }
}

/// A register value as a person reads it: small numbers in decimal
/// (negative ones signed), anything else in hexadecimal.
pub fn signed_or_hex(value: u64) -> String {
    let signed = value as i64;
    if (-0x10000..=0xffff).contains(&signed) { signed.to_string() } else { hex(value) }
}

/// What a stubbed function does instead of running.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StubReturn {
    /// Returns this value.
    Value(u64),
    /// Returns its argument N (1 is the first).
    Arg(u32),
    /// Leaves the return register as it is.
    Keep,
    /// Ends the run there.
    Stop,
}

impl StubReturn {
    fn wire(&self) -> Value {
        match self {
            StubReturn::Value(value) => json!(value),
            StubReturn::Arg(n) => json!(format!("arg:{n}")),
            StubReturn::Keep => json!("keep"),
            StubReturn::Stop => json!("stop"),
        }
    }

    /// `returns 0`, `returns argument 2`, `returns as is`, `stops`.
    pub fn words(&self) -> String {
        match self {
            StubReturn::Value(value) => format!("returns {}", signed_or_hex(*value)),
            StubReturn::Arg(n) => format!("returns argument {n}"),
            StubReturn::Keep => "returns as is".to_owned(),
            StubReturn::Stop => "stops".to_owned(),
        }
    }
}

/// Memory a stub writes: at `0x…` or `arg:N[+0xOFF]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StubWrite {
    pub at: String,
    pub bytes: Vec<u8>,
}

/// A function the run reaches that does not run but answers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Stub {
    /// Its name (`ReadFile`) or `0x…` address.
    pub function: String,
    pub returns: StubReturn,
    pub writes: Vec<StubWrite>,
}

impl Stub {
    pub fn returning(function: impl Into<String>, value: u64) -> Stub {
        Stub { function: function.into(), returns: StubReturn::Value(value), writes: Vec::new() }
    }

    fn wire(&self) -> Value {
        let mut stub = json!({"function": self.function, "return": self.returns.wire()});
        if !self.writes.is_empty() {
            stub["writes"] = self
                .writes
                .iter()
                .map(|write| json!({"at": write.at, "bytes": write.bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>()}))
                .collect();
        }
        stub
    }
}

/// What a call to a function outside the file that has no stub does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UnknownCalls {
    /// The run stops there.
    #[default]
    Stop,
    /// The call returns this value and the run goes on.
    Return(u64),
}

impl UnknownCalls {
    fn wire(self) -> String {
        match self {
            UnknownCalls::Stop => "stop".to_owned(),
            UnknownCalls::Return(value) => format!("return:{value}"),
        }
    }

    /// `stop`, `return 0`.
    pub fn words(self) -> String {
        match self {
            UnknownCalls::Stop => "stop".to_owned(),
            UnknownCalls::Return(value) => format!("return {}", signed_or_hex(value)),
        }
    }
}

/// Stop at the `hit`th arrival at `address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Until {
    pub address: u64,
    pub hit: u32,
}

/// One run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmulateRequest {
    pub binary: BinaryRef,
    /// Where the run starts: a function's entry.
    pub function: u64,
    pub args: Vec<ArgValue>,
    pub stubs: Vec<Stub>,
    pub unknown_calls: UnknownCalls,
    pub max_instructions: u64,
    pub until: Option<Until>,
    /// Memory to show at the stop (`emulate_until`): `0xADDR:LEN`,
    /// `arg:N:LEN`, `reg:NAME:LEN`.
    pub show: Vec<String>,
}

impl EmulateRequest {
    pub fn new(binary: BinaryRef, function: u64) -> EmulateRequest {
        EmulateRequest {
            binary,
            function,
            args: Vec::new(),
            stubs: Vec::new(),
            unknown_calls: UnknownCalls::Stop,
            max_instructions: DEFAULT_MAX_INSTRUCTIONS,
            until: None,
            show: Vec::new(),
        }
    }

    /// A packed program's first run: from its entry, every call outside the
    /// file returning 0, as far as the engine lets it, to see whether it
    /// reaches code it wrote itself ([`Run::unpacked`]).
    pub fn unpacking(binary: BinaryRef, entry: u64) -> EmulateRequest {
        EmulateRequest { unknown_calls: UnknownCalls::Return(0), max_instructions: MAX_INSTRUCTIONS, ..EmulateRequest::new(binary, entry) }
    }

    pub fn tool(&self) -> &'static str {
        if self.until.is_some() { "emulate_until" } else { "emulate_function" }
    }

    pub fn arguments(&self) -> Value {
        let mut arguments = json!({
            "address": hex(self.function),
            "args": self.args.iter().take(MAX_ARGS).map(ArgValue::wire).collect::<Vec<_>>(),
            "stubs": self.stubs.iter().map(Stub::wire).collect::<Vec<_>>(),
            "unknown_calls": self.unknown_calls.wire(),
            "max_instructions": self.max_instructions.clamp(1, MAX_INSTRUCTIONS),
            "trace": TRACE,
            "coverage": true,
            "limit": RANGES_PAGE,
            "detail": "full",
            "budget_ms": PREPARE_BUDGET_MS,
        });
        if let Some(until) = self.until {
            arguments["until"] = json!(hex(until.address));
            arguments["hit"] = json!(until.hit.max(1));
            arguments["show"] = json!(self.show);
        }
        self.binary.insert(&mut arguments);
        arguments
    }
}

/// Why a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    Returned,
    /// `emulate_until` got there.
    Reached,
    InstructionLimit,
    UnmodeledInstruction,
    StoppedAtCall,
    MemoryFault,
    BadStub,
    CallDepthLimit,
    MemoryLimit,
    UndefinedValue,
    Trap,
    SystemCall,
    CodeNotFound,
    TimeLimit,
    Other(String),
}

impl StopReason {
    pub fn parse(value: &Value) -> StopReason {
        match value.as_str().unwrap_or_default() {
            "returned" => StopReason::Returned,
            "reached" => StopReason::Reached,
            "instruction_limit" => StopReason::InstructionLimit,
            "unmodeled_instruction" => StopReason::UnmodeledInstruction,
            "stopped_at_call" => StopReason::StoppedAtCall,
            "memory_fault" => StopReason::MemoryFault,
            "bad_stub" => StopReason::BadStub,
            "call_depth_limit" => StopReason::CallDepthLimit,
            "memory_limit" | "resident_memory_limit" => StopReason::MemoryLimit,
            "undefined_value" => StopReason::UndefinedValue,
            "trap" => StopReason::Trap,
            "system_call" => StopReason::SystemCall,
            "code_not_found" => StopReason::CodeNotFound,
            "wall_clock_limit" => StopReason::TimeLimit,
            other => StopReason::Other(text::label(&other.replace('_', " "))),
        }
    }
}

/// Where and why a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stop {
    pub reason: StopReason,
    /// The instruction it stopped at.
    pub at: Option<u64>,
    /// A call's target.
    pub target: Option<u64>,
    /// A call's target's name.
    pub name: Option<String>,
    /// A fault's address.
    pub address: Option<u64>,
    /// The engine's explanation.
    pub why: Option<String>,
}

impl Stop {
    fn parse(value: &Value) -> Option<Stop> {
        value.is_object().then(|| Stop {
            reason: StopReason::parse(&value["reason"]),
            at: parse_address(&value["at"]),
            target: parse_address(&value["target"]),
            name: value["name"].as_str().map(text::label),
            address: parse_address(&value["address"]),
            why: value["why"].as_str().map(text::label),
        })
    }

    /// The Stopped fact: `returned normally`, `at a call to CreateFileW`.
    pub fn words(&self) -> String {
        let at = self.at.map(|at| format!(" at {}", hex(at))).unwrap_or_default();
        match &self.reason {
            StopReason::Returned => "returned normally".to_owned(),
            StopReason::Reached => format!("reached{at}"),
            StopReason::InstructionLimit => "at the instruction limit".to_owned(),
            StopReason::UnmodeledInstruction => format!("at an instruction it can't run{at}"),
            StopReason::StoppedAtCall => {
                let callee = self.name.clone().or_else(|| self.target.map(hex)).unwrap_or_else(|| "a function".to_owned());
                format!("at a call to {callee}")
            }
            StopReason::MemoryFault => match self.address {
                Some(address) => format!("reading or writing {} failed", hex(address)),
                None => format!("a memory fault{at}"),
            },
            StopReason::BadStub => format!("a stub could not answer{at}"),
            StopReason::CallDepthLimit => "at the call depth limit".to_owned(),
            StopReason::MemoryLimit => "at the memory limit".to_owned(),
            StopReason::UndefinedValue => format!("at an unknown value{at}"),
            StopReason::Trap => format!("at a trap{at}"),
            StopReason::SystemCall => format!("at a system call{at}"),
            StopReason::CodeNotFound => format!("no code to run{at}"),
            StopReason::TimeLimit => "at the time limit".to_owned(),
            StopReason::Other(other) => format!("{other}{at}"),
        }
    }
}

/// What the function returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Returned {
    /// rax or x0.
    pub value: u64,
}

impl Returned {
    /// `3`, `-1`, `0x7fd000000000`.
    pub fn words(&self) -> String {
        signed_or_hex(self.value)
    }
}

/// How a call was answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallKind {
    /// The callee ran in the emulator.
    Emulated,
    /// A stub answered.
    Stub,
    /// A stub ended the run.
    StubStop,
    /// A built-in stub (memcpy, strlen, malloc, …) answered.
    Builtin,
    /// Outside the file with no stub: returned the value asked for.
    Unknown,
    /// Outside the file with no stub: the run stopped.
    Stopped,
    Other(String),
}

/// One call the run made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The call instruction.
    pub at: u64,
    pub target: u64,
    pub kind: CallKind,
    /// The call depth the engine reports: the callee's for an emulated
    /// call, the caller's otherwise.
    pub depth: u32,
    pub name: Option<String>,
    /// What a stub or a skipped call returned.
    pub returned: Option<u64>,
    pub tail: bool,
}

impl Call {
    fn parse(value: &Value) -> Option<Call> {
        Some(Call {
            at: parse_address(&value["at"])?,
            target: parse_address(&value["target"])?,
            kind: match value["kind"].as_str().unwrap_or_default() {
                "emulated" => CallKind::Emulated,
                "stub" => CallKind::Stub,
                "stub_stop" => CallKind::StubStop,
                "builtin" => CallKind::Builtin,
                "unknown_return" => CallKind::Unknown,
                "stopped" => CallKind::Stopped,
                other => CallKind::Other(text::label(other)),
            },
            depth: value["depth"].as_u64().unwrap_or(0) as u32,
            name: value["name"].as_str().map(text::label),
            returned: parse_address(&value["returned"]),
            tail: value["tail_call"].as_bool().unwrap_or(false),
        })
    }

    /// The depth of the function the call is in: 0 for the entry's own
    /// calls.
    pub fn caller_depth(&self) -> u32 {
        match self.kind {
            CallKind::Emulated => self.depth.saturating_sub(1),
            _ => self.depth,
        }
    }

    /// The callee's name: its own, else `sub_<address>` as the C names it.
    pub fn callee(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("sub_{:x}", self.target))
    }
}

/// A range the run wrote outside the stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrittenRange {
    pub address: u64,
    pub length: u64,
    /// `heap`, `.data`, … as the engine names the region.
    pub region: Option<String>,
    /// The bytes as text, when they read as text.
    pub text: Option<String>,
}

/// The memory a run wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Written {
    /// The first page of ranges outside the stack.
    pub ranges: Vec<WrittenRange>,
    /// Every range outside the stack.
    pub total_ranges: usize,
    /// Every distinct byte written, the stack's included.
    pub bytes: u64,
    pub stack_bytes: u64,
}

impl Written {
    fn parse(value: &Value) -> Written {
        let ranges = value["ranges"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        Some(WrittenRange {
                            address: parse_address(&row["address"])?,
                            length: row["length"].as_u64()?,
                            region: row["region"].as_str().map(text::label),
                            text: row["text"].as_str().map(text::label),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Written {
            total_ranges: value["total_ranges"].as_u64().map_or(ranges.len(), |total| total as usize),
            ranges,
            bytes: value["bytes_written"].as_u64().unwrap_or(0),
            stack_bytes: value["stack_bytes_written"].as_u64().unwrap_or(0),
        }
    }

    /// The Wrote fact: `4 bytes on the stack`, `12 bytes on the stack ·
    /// 16 bytes in heap`, `nothing`.
    pub fn words(&self) -> String {
        let mut parts = Vec::new();
        if self.stack_bytes > 0 {
            parts.push(format!("{} on the stack", plural(self.stack_bytes as usize, "byte")));
        }
        let mut regions: BTreeMap<&str, u64> = BTreeMap::new();
        for range in &self.ranges {
            let entry = regions.entry(range.region.as_deref().unwrap_or("memory")).or_default();
            *entry = entry.saturating_add(range.length);
        }
        let listed: u64 = regions.values().copied().fold(0u64, u64::saturating_add);
        for (region, bytes) in regions {
            parts.push(format!("{} in {region}", plural(bytes as usize, "byte")));
        }
        // Ranges past the first page are counted, not listed.
        let rest = self.bytes.saturating_sub(self.stack_bytes.saturating_add(listed));
        if rest > 0 && self.total_ranges > self.ranges.len() {
            parts.push(format!("{} elsewhere", plural(rest as usize, "byte")));
        }
        if parts.is_empty() { "nothing".to_owned() } else { parts.join(" · ") }
    }
}

/// One instruction of the trace and the registers it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceStep {
    pub at: u64,
    pub instruction: Option<String>,
    /// Register (its full name: `rax`) and value.
    pub wrote: Vec<(String, u128)>,
}

impl TraceStep {
    fn parse(value: &Value) -> Option<TraceStep> {
        let wrote = value["wrote"]
            .as_object()
            .map(|registers| {
                registers
                    .iter()
                    .filter_map(|(name, value)| {
                        let digits = value.as_str()?.strip_prefix("0x")?;
                        Some((text::label(name), u128::from_str_radix(digits, 16).ok()?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(TraceStep { at: parse_address(&value["at"])?, instruction: value["instruction"].as_str().map(text::line), wrote })
    }
}

/// A jump the entry function took, and how often.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Jump {
    pub from: u64,
    pub to: u64,
    pub count: u32,
}

/// Every instruction of the entry function's own frame that ran, with
/// counts, and the jumps it took (`coverage`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub instructions: Vec<(u64, u32)>,
    pub jumps: Vec<Jump>,
    /// The engine kept only the first rows.
    pub truncated: bool,
}

impl Coverage {
    fn parse(value: &Value) -> Option<Coverage> {
        let rows = value["instructions"].as_array()?;
        let instructions =
            rows.iter().filter_map(|row| Some((parse_address(&row["at"])?, row["count"].as_u64()?.min(u32::MAX as u64) as u32))).collect();
        let jumps = value["jumps"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        Some(Jump {
                            from: parse_address(&row["from"])?,
                            to: parse_address(&row["to"])?,
                            count: row["count"].as_u64()?.min(u32::MAX as u64) as u32,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Coverage { instructions, jumps, truncated: value["truncated"].as_bool().unwrap_or(false) })
    }
}

/// The instructions that ran, as far as the reply tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    /// Instruction address → times it ran.
    pub counts: BTreeMap<u64, u32>,
    /// Every instruction of the run is here (else only the last ones the
    /// trace kept, or the first ones coverage kept).
    pub whole: bool,
    /// Instructions in the order they ran, when known (the trace).
    pub order: Vec<u64>,
}

/// Where a packed program's first run got to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unpacking {
    /// It ran an instruction it had written itself: the unpacked code.
    Reached { at: u64, after: u64 },
    /// It stopped first.
    NotReached { stop: Option<Stop>, after: u64 },
}

/// A register's value at the stop.
pub type Register = (String, u128);

/// A memory view at the stop (`emulate_until`'s `show`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryView {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub text: Option<String>,
}

/// A reply of `emulate_function` or `emulate_until`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub status: Status,
    /// Why there is no answer (not found, unsupported, failed).
    pub message: Option<String>,
    pub preparing: Option<Preparing>,
    /// The entry the run started at, and its name.
    pub function: Option<u64>,
    pub name: Option<String>,
    pub stop: Option<Stop>,
    /// Instructions executed, callees' included.
    pub instructions: u64,
    pub returned: Option<Returned>,
    pub calls: Vec<Call>,
    pub calls_total: u64,
    pub written: Written,
    /// Code the run overwrote, and its overwritten instructions that ran
    /// (as originally read: the engine never runs the new bytes).
    pub code_written: Vec<(u64, u64)>,
    pub stale: Vec<u64>,
    pub registers: Vec<Register>,
    pub views: Vec<MemoryView>,
    pub trace: Vec<TraceStep>,
    pub coverage: Option<Coverage>,
    pub assumptions: Vec<String>,
    pub partial_reasons: Vec<String>,
}

impl Run {
    pub fn parse(reply: &Value) -> Run {
        let status = Status::parse(&reply["status"]);
        let has_answer = status.has_answer() && reply["stop"].is_object();
        let addresses = |value: &Value| value.as_array().map(|rows| rows.iter().filter_map(parse_address).collect()).unwrap_or_default();
        Run {
            message: (!has_answer).then(|| reply_message(reply, "The run did not start.")),
            preparing: (status == Status::Preparing).then(|| Preparing::parse(reply)),
            function: parse_address(&reply["function"]["address"]),
            name: reply["function"]["name"].as_str().map(text::label),
            stop: Stop::parse(&reply["stop"]),
            instructions: reply["instructions"].as_u64().unwrap_or(0),
            returned: ["rax", "x0"].iter().find_map(|key| parse_address(&reply["return"][*key])).map(|value| Returned { value }),
            calls: reply["calls"]["rows"].as_array().map(|rows| rows.iter().filter_map(Call::parse).collect()).unwrap_or_default(),
            calls_total: reply["calls"]["total"].as_u64().unwrap_or(0),
            written: Written::parse(&reply["memory_written"]),
            code_written: reply["code_written"]["ranges"]
                .as_array()
                .map(|rows| rows.iter().filter_map(|row| Some((parse_address(&row["address"])?, row["length"].as_u64()?))).collect())
                .unwrap_or_default(),
            stale: addresses(&reply["code_written"]["stale_instructions_executed"]),
            registers: reply["registers"]
                .as_object()
                .map(|registers| {
                    registers
                        .iter()
                        .filter_map(|(name, value)| {
                            let digits = value.as_str()?.strip_prefix("0x")?;
                            Some((text::label(name), u128::from_str_radix(digits, 16).ok()?))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            views: reply["memory"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| {
                            Some(MemoryView {
                                address: parse_address(&row["address"])?,
                                bytes: parse_hex(row["bytes"].as_str()?)?,
                                text: row["text"].as_str().map(text::label),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            trace: reply["trace"].as_array().map(|rows| rows.iter().filter_map(TraceStep::parse).collect()).unwrap_or_default(),
            coverage: Coverage::parse(&reply["coverage"]),
            assumptions: string_list(&reply["assumptions"]),
            partial_reasons: partial_reasons(reply),
            status,
        }
    }

    /// The run has an answer (it may have stopped early).
    pub fn ran_at_all(&self) -> bool {
        self.stop.is_some()
    }

    /// The instructions that ran: the entry frame's coverage when the
    /// engine gives it, else the trace's last instructions.
    pub fn ran(&self) -> Ran {
        let order: Vec<u64> = self.trace.iter().map(|step| step.at).collect();
        if let Some(coverage) = &self.coverage {
            return Ran { counts: coverage.instructions.iter().copied().collect(), whole: !coverage.truncated, order };
        }
        let mut counts = BTreeMap::new();
        for at in &order {
            *counts.entry(*at).or_insert(0u32) += 1;
        }
        // The trace holds every instruction only when the run was no
        // longer than it.
        let whole = self.instructions <= order.len() as u64;
        Ran { counts, whole, order }
    }

    /// What an emulated call returned: the last value its callee wrote to
    /// the return register before the run came back past the call, from
    /// the trace. `None` when the trace does not hold the call.
    pub fn call_returned(&self, call: &Call) -> Option<u64> {
        if let Some(value) = call.returned {
            return Some(value);
        }
        let start = self.trace.iter().rposition(|step| step.at == call.at)?;
        // The call instruction is at most 15 bytes: the run is back at the
        // caller at the first instruction past it.
        let back = self.trace[start + 1..].iter().position(|step| step.at > call.at && step.at <= call.at.saturating_add(15))? + start + 1;
        self.trace[start + 1..back]
            .iter()
            .rev()
            .find_map(|step| step.wrote.iter().find(|(name, _)| name == "rax" || name == "x0").map(|(_, value)| *value as u64))
    }

    /// For a packed program: whether the run got to code it wrote, and
    /// where. The engine runs an overwritten instruction as it was before
    /// and lists it; a jump into written memory that holds no code ends
    /// the run there.
    pub fn unpacked(&self) -> Unpacking {
        if let Some(at) = self.stale.first() {
            return Unpacking::Reached { at: *at, after: self.instructions };
        }
        let written = |address: u64| {
            self.code_written
                .iter()
                .chain(self.written.ranges.iter().map(|range| (range.address, range.length)).collect::<Vec<_>>().iter())
                .any(|(start, length)| address.checked_sub(*start).is_some_and(|offset| offset < *length))
        };
        if let Some(stop) = &self.stop
            && matches!(stop.reason, StopReason::MemoryFault | StopReason::CodeNotFound)
            && let Some(at) = stop.at.filter(|at| written(*at))
        {
            return Unpacking::Reached { at, after: self.instructions };
        }
        Unpacking::NotReached { stop: self.stop.clone(), after: self.instructions }
    }
}

/// A count as the design writes it: `1,204`.
pub fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn arguments_encode_as_the_engine_reads_them() {
        let bytes = ArgKind::Bytes.parse("68 65 6c 6c 6f 20 c3 a9").unwrap();
        assert_eq!(bytes.wire(), json!("hex:68656c6c6f20c3a9"));
        assert_eq!(bytes.preview().unwrap(), "\"hello é\" as UTF-8");
        assert_eq!(bytes.field(), "68 65 6c 6c 6f 20 c3 a9");
        assert_eq!(ArgKind::Bytes.parse("68656C").unwrap(), ArgValue::Bytes(vec![0x68, 0x65, 0x6c]));
        assert_eq!(ArgKind::Bytes.parse("ff 00").unwrap().preview().unwrap(), "2 bytes");
        assert!(ArgKind::Bytes.parse("6").is_err() && ArgKind::Bytes.parse("zz").is_err() && ArgKind::Bytes.parse(" ").is_err());

        assert_eq!(ArgKind::Number.parse("8").unwrap().wire(), json!(8));
        assert_eq!(ArgKind::Number.parse("0x7f").unwrap(), ArgValue::Number(0x7f));
        assert_eq!(ArgKind::Number.parse("-1").unwrap(), ArgValue::Number(u64::MAX));
        assert_eq!(ArgValue::Number(u64::MAX).field(), "-1");
        assert!(ArgKind::Number.parse("eight").is_err());

        let text = ArgKind::Text.parse("hello é").unwrap();
        assert_eq!(text.wire(), json!("str:hello é"));
        assert_eq!(ArgKind::WideText.parse("a.txt").unwrap().wire(), json!("wstr:a.txt"));
        assert_eq!(ArgKind::WideText.parse("a.txt").unwrap().preview().unwrap(), "\"a.txt\" as UTF-16");
        assert_eq!(ArgKind::Buffer.parse("16").unwrap().wire(), json!("buf:16"));
        assert!(ArgKind::Buffer.parse("0").is_err());
    }

    #[test]
    fn a_request_names_every_option() {
        let mut request = EmulateRequest::new(BinaryRef::Id("ab".repeat(32)), 0x180001000);
        request.args = vec![ArgValue::Bytes(b"hi".to_vec()), ArgValue::Number(8)];
        request.stubs = vec![
            Stub::returning("lookup", 0),
            Stub {
                function: "read_block".into(),
                returns: StubReturn::Value(1),
                writes: vec![StubWrite { at: "arg:4".into(), bytes: vec![8, 0, 0, 0] }],
            },
        ];
        let arguments = request.arguments();
        assert_eq!(request.tool(), "emulate_function");
        assert_eq!(arguments["address"], "0x180001000");
        assert_eq!(arguments["args"], json!(["hex:6869", 8]));
        assert_eq!(arguments["stubs"][0], json!({"function": "lookup", "return": 0}));
        assert_eq!(arguments["stubs"][1]["writes"], json!([{"at": "arg:4", "bytes": "08000000"}]));
        assert_eq!(arguments["unknown_calls"], "stop");
        assert_eq!(arguments["trace"], 256);
        assert_eq!(arguments["coverage"], true);
        assert!(arguments.get("until").is_none());

        request.until = Some(Until { address: 0x180001030, hit: 0 });
        request.unknown_calls = UnknownCalls::Return(0);
        let arguments = request.arguments();
        assert_eq!(request.tool(), "emulate_until");
        assert_eq!((arguments["until"].as_str(), arguments["hit"].as_u64()), (Some("0x180001030"), Some(1)));
        assert_eq!(arguments["unknown_calls"], "return:0");
    }

    /// `adjust_sample` of the test fixture `switch-O0.dll` run with 3 and 10
    /// (case 3: `10 & 0x733`): the engine's reply, its trace cut to the
    /// first and last rows; the call rows are hand-written in the engine's
    /// shape (the function calls nothing).
    fn fixture_run() -> Value {
        json!({
            "status": "complete", "binary_id": "8110a9981c1bec42bd086ebd2a20cdf540735294ff9afbc0491dbb2c0e62d8f4",
            "function": {"address": "0x180001000", "indexed_start": true, "name": "adjust_sample"},
            "entry": {"address": "0x180001000", "convention": "microsoft_x64",
                      "arguments": [{"index": 1, "place": "rcx", "value": "0x3"}, {"index": 2, "place": "rdx", "value": "0xa"}]},
            "stop": {"reason": "returned"}, "instructions": 21,
            "return": {"low32": "0x2", "rax": "0x2", "rdx": "0xa", "signed": 2, "xmm0_low64": "0x0"},
            "calls": {"rows": [
                {"arguments": ["0x7fd000000000", "0x8"], "at": "0x180001020", "depth": 0, "kind": "stub",
                 "name": "lookup", "note": "stub 0", "returned": "0x0", "target": "0x7ffe000007b0"},
                {"arguments": ["0x7fd000000000", "0x8"], "at": "0x180001040", "depth": 1, "kind": "emulated", "target": "0x180001100"},
                {"arguments": ["0xfde9", "0x8"], "at": "0x180001120", "depth": 1, "kind": "builtin", "name": "strlen",
                 "returned": "0x7", "target": "0x7ffe00000e40"}
            ], "total": 3, "truncated": false},
            "memory_written": {"bytes_written": 20, "next_offset": null, "offset": 0, "ranges": [], "stack_bytes_written": 20,
                               "stack_listed": false, "total_ranges": 0},
            "trace": [
                {"at": "0x180001000", "instruction": "sub rsp,18h", "wrote": {"rsp": "0x7fefffffefe0"}},
                {"at": "0x1800010a9", "instruction": "ret", "wrote": {"rsp": "0x7feffffff000"}}
            ],
            "assumptions": ["Arguments are placed by the microsoft_x64 convention, integer and pointer classes only."],
            "partial_reasons": []
        })
    }

    #[test]
    fn a_reply_reads_whole() {
        let run = Run::parse(&fixture_run());
        assert_eq!(run.status, Status::Complete);
        assert!(run.message.is_none() && run.ran_at_all());
        assert_eq!((run.function, run.name.as_deref()), (Some(0x180001000), Some("adjust_sample")));
        assert_eq!(run.stop.as_ref().unwrap().words(), "returned normally");
        assert_eq!(run.returned.unwrap().words(), "2");
        assert_eq!(run.instructions, 21);
        assert_eq!(run.calls.len(), 3);
        assert_eq!(run.calls[0].callee(), "lookup");
        assert_eq!((run.calls[0].kind.clone(), run.calls[0].returned), (CallKind::Stub, Some(0)));
        assert_eq!((run.calls[1].callee(), run.calls[1].caller_depth()), ("sub_180001100".to_owned(), 0));
        assert_eq!((run.calls[2].kind.clone(), run.calls[2].caller_depth()), (CallKind::Builtin, 1));
        assert_eq!(run.written.words(), "20 bytes on the stack");
        assert_eq!(run.trace[1].wrote, vec![("rsp".to_owned(), 0x7feffffff000)]);
        // 21 instructions, 2 traced and no coverage: only the last ones.
        let ran = run.ran();
        assert!(!ran.whole);
        assert_eq!(ran.counts.get(&0x180001000), Some(&1));
    }

    #[test]
    fn coverage_is_preferred_to_the_trace() {
        let mut reply = fixture_run();
        reply["coverage"] = json!({"instructions": [{"at": "0x180001000", "count": 1}, {"at": "0x180001057", "count": 1}],
                                   "jumps": [{"from": "0x180001030", "to": "0x180001057", "count": 1}], "truncated": false});
        let run = Run::parse(&reply);
        let ran = run.ran();
        assert!(ran.whole);
        assert_eq!(ran.counts.get(&0x180001057), Some(&1));
        assert_eq!(ran.order.len(), 2);
        assert_eq!(run.coverage.unwrap().jumps, [Jump { from: 0x180001030, to: 0x180001057, count: 1 }]);
    }

    #[test]
    fn stops_and_failures_read_as_words() {
        let reply = json!({"status": "partial", "stop": {"reason": "stopped_at_call", "at": "0x180001020", "target": "0x7ffe00000980",
                           "name": "open_input"}, "instructions": 14, "partial_reasons": ["the run stopped: stopped_at_call"]});
        let run = Run::parse(&reply);
        assert_eq!(run.stop.as_ref().unwrap().words(), "at a call to open_input");
        assert!(run.returned.is_none());
        assert_eq!(run.written.words(), "nothing");
        let missing = Run::parse(&json!({"status": "not_found", "message": "The name is not a function with code in this image."}));
        assert!(!missing.ran_at_all());
        assert_eq!(missing.message.as_deref(), Some("The name is not a function with code in this image."));
    }

    #[test]
    fn an_emulated_call_returns_what_its_callee_left_in_rax() {
        let reply = json!({"status": "complete", "stop": {"reason": "returned"}, "instructions": 6,
        "calls": {"rows": [{"at": "0x1000", "target": "0x2000", "kind": "emulated", "depth": 1}], "total": 1},
        "trace": [
            {"at": "0x1000", "wrote": {"rsp": "0x7ff8"}},
            {"at": "0x2000", "wrote": {"rax": "0x5"}},
            {"at": "0x2004", "wrote": {"rax": "0x0"}},
            {"at": "0x2008", "wrote": {"rsp": "0x8000"}},
            {"at": "0x1005", "wrote": {"rax": "0x9"}}
        ]});
        let run = Run::parse(&reply);
        assert_eq!(run.call_returned(&run.calls[0]), Some(0));
        let missing = Call { at: 0x3000, ..run.calls[0].clone() };
        assert_eq!(run.call_returned(&missing), None);
    }

    #[test]
    fn an_unpacker_is_seen_running_what_it_wrote() {
        let stale = json!({"status": "partial", "stop": {"reason": "instruction_limit", "at": "0x401500"}, "instructions": 50000000,
            "code_written": {"ranges": [{"address": "0x401000", "length": 4096}], "stale_instructions_executed": ["0x401000"]}});
        assert_eq!(Run::parse(&stale).unpacked(), Unpacking::Reached { at: 0x401000, after: 50_000_000 });
        let heap = json!({"status": "partial", "stop": {"reason": "memory_fault", "at": "0x7fe000000010", "access": "execute"},
            "instructions": 900, "memory_written": {"ranges": [{"address": "0x7fe000000000", "length": 64, "region": "heap"}],
            "total_ranges": 1, "bytes_written": 64, "stack_bytes_written": 0}});
        assert_eq!(Run::parse(&heap).unpacked(), Unpacking::Reached { at: 0x7fe000000010, after: 900 });
        let plain = json!({"status": "complete", "stop": {"reason": "returned"}, "instructions": 30});
        assert!(matches!(Run::parse(&plain).unpacked(), Unpacking::NotReached { after: 30, .. }));
    }

    #[test]
    fn counts_and_values_read_as_the_design_writes_them() {
        assert_eq!(grouped(1204), "1,204");
        assert_eq!(grouped(1_000_000), "1,000,000");
        assert_eq!(grouped(95), "95");
        assert_eq!(signed_or_hex(3), "3");
        assert_eq!(signed_or_hex(0x7fd000000000), "0x7fd000000000");
        assert_eq!(StubReturn::Value(0).words(), "returns 0");
        assert_eq!(UnknownCalls::Stop.words(), "stop");
    }
}
