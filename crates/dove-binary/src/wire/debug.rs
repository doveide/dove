//! The live debugger (`debug_open`, `debug_breakpoint`, `debug_run`,
//! `debug_read`, `debug_write`, `debug_close`): a program started by one of
//! the user's debug targets, spoken to over the GDB remote protocol.
//!
//! What the process shows (registers, memory, the stop, console output) is
//! observed; where a run-time address lands in the stored binary (the
//! function, the pseudocode line) is the engine's inference from the slide.
//! The register diff, the memory rows and the stack words are worked out
//! here from observed values; a stack word's function is inferred.

use serde_json::{Value, json};

use super::common::{BinaryRef, Status, hex, parse_address};
use super::text;

/// How long a run call waits for a stop before answering `running`; the
/// view then waits again, so a long run never blocks a call for long.
pub const RUN_WAIT_MS: u64 = 5_000;
/// The most bytes one memory read asks for.
pub const MAX_READ: usize = 65_536;
/// Bytes of a memory row.
pub const ROW_BYTES: usize = 8;

/// Where a request points: a run-time address, the stored binary's static
/// address (moved by the slide), or a function of the binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Runtime(u64),
    Static(u64),
    Function(String),
}

impl Location {
    fn insert(&self, arguments: &mut Value) {
        match self {
            Location::Runtime(address) => arguments["address"] = json!(hex(*address)),
            Location::Static(address) => arguments["static_address"] = json!(hex(*address)),
            Location::Function(name) => arguments["function"] = json!(name),
        }
    }
}

/// How to resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    Continue,
    /// One instruction.
    Step,
    /// Keep waiting for a running target.
    Wait,
    Interrupt,
}

impl Run {
    fn wire(self) -> &'static str {
        match self {
            Run::Continue => "continue",
            Run::Step => "step",
            Run::Wait => "wait",
            Run::Interrupt => "interrupt",
        }
    }
}

fn with_binary(binary: &BinaryRef, mut arguments: Value) -> Value {
    binary.insert(&mut arguments);
    arguments
}

/// `debug_open` with the debug target the engine knows as `profile`.
pub fn open(binary: &BinaryRef, profile: &str) -> Value {
    with_binary(binary, json!({ "profile": profile }))
}

/// `debug_breakpoint`: set or clear a code breakpoint.
pub fn breakpoint(binary: &BinaryRef, set: bool, at: &Location) -> Value {
    let mut arguments = with_binary(binary, json!({ "action": if set { "set" } else { "clear" } }));
    at.insert(&mut arguments);
    arguments
}

/// `debug_run`.
pub fn run(binary: &BinaryRef, run: Run) -> Value {
    with_binary(binary, json!({ "action": run.wire(), "timeout_ms": RUN_WAIT_MS }))
}

/// `debug_read` of the last stop, mapped again.
pub fn read_stop(binary: &BinaryRef) -> Value {
    with_binary(binary, json!({ "what": "stop" }))
}

/// `debug_read` of the stopped thread's integer registers.
pub fn read_registers(binary: &BinaryRef) -> Value {
    with_binary(binary, json!({ "what": "registers" }))
}

/// `debug_read` of the connection's state, with the debug server's own
/// diagnostics ([`server_output`]).
pub fn read_state(binary: &BinaryRef) -> Value {
    with_binary(binary, json!({ "what": "state", "detail": "full" }))
}

/// The last of what the debug target's command wrote to its error output
/// (a `state` answer's diagnostics): where `gdbserver -` and lldb-server
/// put the program's own output, its protocol owning standard output.
pub fn server_output(reply: &Value) -> Option<String> {
    reply["connection"]["diagnostics"]["stderr_tail"].as_str().filter(|tail| !tail.is_empty()).map(text::document)
}

/// `debug_read` of the breakpoints the connection set.
pub fn read_breakpoints(binary: &BinaryRef) -> Value {
    with_binary(binary, json!({ "what": "breakpoints" }))
}

/// `debug_read` of `length` bytes at `at`.
pub fn read_memory(binary: &BinaryRef, at: &Location, length: usize) -> Value {
    let mut arguments = with_binary(binary, json!({ "what": "memory", "length": length.clamp(1, MAX_READ) }));
    at.insert(&mut arguments);
    arguments
}

/// `debug_write` of a register.
pub fn write_register(binary: &BinaryRef, name: &str, value: u64) -> Value {
    with_binary(binary, json!({ "what": "register", "name": name, "value": hex(value) }))
}

/// `debug_write` of bytes into memory.
pub fn write_memory(binary: &BinaryRef, address: u64, bytes: &[u8]) -> Value {
    let hex_bytes: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    with_binary(binary, json!({ "what": "memory", "address": hex(address), "hex": hex_bytes }))
}

/// `debug_close`: the program the target started is killed.
pub fn close(binary: &BinaryRef) -> Value {
    with_binary(binary, json!({ "kill": true }))
}

/// The connection's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunState {
    Stopped,
    Running,
    Exited,
    /// The debug server went away.
    Lost,
    Closed,
    /// No connection.
    #[default]
    None,
}

impl RunState {
    fn parse(value: &Value) -> RunState {
        match value.as_str() {
            Some("stopped") => RunState::Stopped,
            Some("running") => RunState::Running,
            Some("exited") => RunState::Exited,
            Some("lost") => RunState::Lost,
            Some("closed") => RunState::Closed,
            _ => RunState::None,
        }
    }
}

/// Why the process stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Stopped before running anything (the server started it).
    Initial,
    Breakpoint,
    Step,
    Watchpoint,
    Interrupted,
    Signal,
    Exited,
    Killed,
    Other(String),
}

impl StopReason {
    fn parse(value: &Value) -> StopReason {
        match value.as_str().unwrap_or_default() {
            "initial" => StopReason::Initial,
            "breakpoint" | "swbreak" | "hwbreak" | "hardware_breakpoint" => StopReason::Breakpoint,
            "step" => StopReason::Step,
            "watch" | "rwatch" | "awatch" | "watchpoint" => StopReason::Watchpoint,
            "interrupted" => StopReason::Interrupted,
            "signal" => StopReason::Signal,
            "exited" => StopReason::Exited,
            "killed" => StopReason::Killed,
            other => StopReason::Other(text::label(other)),
        }
    }
}

/// The pseudocode line the engine maps the pc to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedLine {
    /// Counted from 0, as the decompilation's lines are.
    pub index: usize,
    /// The line's own instruction is the pc's (else the line before or
    /// after it stands in).
    pub exact: bool,
    pub source_address: Option<u64>,
    /// The line as the engine decompiled it, to find it among the lines
    /// a view shows.
    pub text: String,
}

/// Where the pc lands in the stored binary (inferred).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mapping {
    /// `mapped`, `no_line`, `outside_image`, `unmapped`, ….
    pub status: String,
    pub static_address: Option<u64>,
    /// The function's entry (static) and name.
    pub function: Option<(u64, String)>,
    pub line: Option<MappedLine>,
    /// Run-time minus static address.
    pub slide: Option<i128>,
    /// Why the place is not known, in the engine's words.
    pub reason: Option<String>,
}

fn parse_slide(value: &Value) -> Option<i128> {
    let text = value.as_str()?;
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let magnitude = i128::from(u64::from_str_radix(digits.strip_prefix("0x")?, 16).ok()?);
    Some(if negative { -magnitude } else { magnitude })
}

impl Mapping {
    fn parse(value: &Value) -> Mapping {
        let function = &value["function"];
        let line = &value["line"];
        Mapping {
            status: text::label(value["status"].as_str().unwrap_or_default()),
            static_address: parse_address(&value["static_address"]),
            function: parse_address(&function["address"]).map(|entry| {
                let name = function["name"].as_str().map_or_else(|| format!("sub_{entry:x}"), text::label);
                (entry, name)
            }),
            line: line["index"].as_u64().and_then(|index| usize::try_from(index).ok()).map(|index| MappedLine {
                index,
                exact: line["status"] == "exact",
                source_address: parse_address(&line["source_address"]),
                text: text::line(line["text"].as_str().unwrap_or_default()),
            }),
            slide: parse_slide(&value["slide"]),
            reason: value["reason"].as_str().or_else(|| value["slide_note"].as_str()).map(text::label),
        }
    }
}

/// One register's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Register {
    pub name: String,
    /// `None`: wider than 64 bits, or unavailable.
    pub value: Option<u64>,
}

/// The integer registers of an answer, in the order a debugger shows them
/// ([`register_order`]); the engine's object has no order of its own.
fn parse_registers(value: &Value) -> Vec<Register> {
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let mut registers: Vec<Register> =
        map.iter().map(|(name, value)| Register { name: text::label(name), value: parse_address(value) }).collect();
    registers.sort_by_key(|register| register_order(&register.name));
    registers
}

/// x86-64 in the order of the C3 frame (the first twelve fill its two
/// columns), then the rest; AArch64 by number.
const X86_64_ORDER: &[&str] = &[
    "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r12", "rip", "r10", "r11", "r13", "r14", "r15", "eflags",
    "rflags", "cs", "ss", "ds", "es", "fs", "gs", "fs_base", "gs_base",
];

/// Where `name` goes among the registers.
pub fn register_order(name: &str) -> (usize, usize, String) {
    if let Some(at) = X86_64_ORDER.iter().position(|known| *known == name) {
        return (0, at, String::new());
    }
    if let Some(n) = name.strip_prefix('x').and_then(|n| n.parse::<usize>().ok()) {
        return (1, n, String::new());
    }
    let named = ["fp", "lr", "sp", "pc", "cpsr"];
    if let Some(at) = named.iter().position(|known| *known == name) {
        return (1, 31 + at, String::new());
    }
    (2, 0, name.to_owned())
}

/// A stop: what the process showed, and where that is in the binary.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stop {
    pub status: Status,
    pub state: RunState,
    pub reason: Option<StopReason>,
    pub signal: Option<u64>,
    pub exit_code: Option<i64>,
    pub thread: Option<String>,
    pub pc: Option<u64>,
    pub registers: Vec<Register>,
    /// The instruction at the pc, decoded by the engine.
    pub instruction: Option<String>,
    /// Bytes of that instruction.
    pub instruction_length: Option<u64>,
    /// What the program wrote, when the server forwards it (`O` packets).
    pub console: Option<String>,
    pub mapping: Mapping,
    pub breakpoints: Option<usize>,
    pub partial_reasons: Vec<String>,
    /// Why there is no stop (failed, lost, busy, still running).
    pub message: Option<String>,
}

impl Stop {
    /// A `debug_open`, `debug_run` or `debug_read what=stop` answer.
    pub fn parse(reply: &Value) -> Stop {
        let observed = &reply["observed"];
        let stop = &observed["stop"];
        let connection = &reply["connection"];
        let status = Status::parse(&reply["status"]);
        let mut state = RunState::parse(&connection["state"]);
        if reply["status"] == "running" {
            state = RunState::Running;
        } else if reply["status"] == "lost" {
            state = RunState::Lost;
        }
        let console = observed["console_output"].as_str().or_else(|| reply["console_output"].as_str()).map(text::document);
        Stop {
            state,
            reason: stop.get("reason").filter(|reason| !reason.is_null()).map(StopReason::parse),
            signal: stop["signal"].as_u64(),
            exit_code: stop["exit_code"].as_i64(),
            thread: stop["thread"].as_str().map(text::label),
            pc: parse_address(&observed["pc"]),
            registers: parse_registers(&observed["registers"]),
            instruction: reply["decoded"]["instruction"].as_str().map(text::label),
            instruction_length: reply["decoded"]["length"].as_u64(),
            console,
            mapping: Mapping::parse(&reply["mapping"]),
            breakpoints: connection["breakpoints"].as_u64().and_then(|n| usize::try_from(n).ok()),
            partial_reasons: super::common::partial_reasons(reply),
            message: reply["message"].as_str().map(text::document),
            status,
        }
    }

    /// The process is stopped and can be read.
    pub fn is_paused(&self) -> bool {
        self.state == RunState::Stopped && self.pc.is_some()
    }

    pub fn register(&self, name: &str) -> Option<u64> {
        self.registers.iter().find(|register| register.name == name).and_then(|register| register.value)
    }

    /// The stack pointer.
    pub fn sp(&self) -> Option<u64> {
        self.register("rsp").or_else(|| self.register("sp"))
    }
}

/// A `debug_read what=registers` answer.
pub fn parse_registers_reply(reply: &Value) -> Result<Vec<Register>, String> {
    match reply["status"].as_str() {
        Some("complete" | "partial") => Ok(parse_registers(&reply["observed"]["registers"])),
        _ => Err(text::label(reply["message"].as_str().unwrap_or("the registers could not be read"))),
    }
}

/// Bytes read from the process.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Memory {
    pub address: u64,
    pub bytes: Vec<u8>,
    /// Bytes asked for; fewer came back when the rest is unreadable.
    pub requested: usize,
    /// The stored binary's address of the first byte, when it is in it.
    pub static_address: Option<u64>,
}

impl Memory {
    /// A `debug_read what=memory` answer.
    pub fn parse(reply: &Value) -> Result<Memory, String> {
        let memory = &reply["observed"]["memory"];
        let (Some(address), Some(digits)) = (parse_address(&memory["address"]), memory["hex"].as_str()) else {
            return Err(text::label(reply["message"].as_str().unwrap_or("the memory could not be read")));
        };
        let bytes = decode_hex(digits).ok_or_else(|| "the memory answer is not hexadecimal".to_owned())?;
        Ok(Memory {
            address,
            requested: memory["requested"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(bytes.len()),
            static_address: parse_address(&reply["mapping"]["static_address"]),
            bytes,
        })
    }

    /// The little-endian word at byte `offset`, when all of it was read.
    pub fn word(&self, offset: usize, width: usize) -> Option<u64> {
        let bytes = self.bytes.get(offset..offset.checked_add(width)?)?;
        Some(bytes.iter().rev().fold(0, |value, byte| (value << 8) | u64::from(*byte)))
    }
}

fn decode_hex(digits: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = digits.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| {
            let high = (pair[0] as char).to_digit(16)?;
            let low = (pair[1] as char).to_digit(16)?;
            Some((high * 16 + low) as u8)
        })
        .collect()
}

/// A breakpoint the connection set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    pub address: u64,
    pub static_address: Option<u64>,
    pub function: Option<String>,
    pub hardware: bool,
}

/// A `debug_read what=breakpoints` answer.
pub fn parse_breakpoints(reply: &Value) -> Result<Vec<Breakpoint>, String> {
    let Some(rows) = reply["breakpoints"].as_array() else {
        return Err(text::label(reply["message"].as_str().unwrap_or("the breakpoints could not be read")));
    };
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(Breakpoint {
                address: parse_address(&row["address"])?,
                static_address: parse_address(&row["static_address"]),
                function: row["function"].as_str().map(text::label),
                hardware: row["kind"] == "hardware",
            })
        })
        .collect())
}

/// A `debug_breakpoint` answer: the run-time address it went to.
pub fn parse_breakpoint_set(reply: &Value) -> Result<(u64, Option<u64>), String> {
    match (reply["status"].as_str(), parse_address(&reply["breakpoint"]["address"])) {
        (Some("complete"), Some(address)) => Ok((address, parse_address(&reply["breakpoint"]["static_address"]))),
        _ => Err(text::label(reply["message"].as_str().unwrap_or("the breakpoint could not be set"))),
    }
}

/// A register as the Registers tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownRegister {
    pub name: String,
    /// `0x` and 16 digits for zero-extended small values ("0x0000000000000005"),
    /// the shortest digits for a pointer-sized one ("0x55d0c8a3e200"), as
    /// the C3 frame writes them.
    pub text: String,
    /// It differs from the stop before (or is new).
    pub changed: bool,
}

/// Small values print at full width so a column of them lines up; wider
/// ones (pointers) print as they are.
pub fn register_text(value: Option<u64>) -> String {
    match value {
        None => "unavailable".to_owned(),
        Some(value) if value < 0x1_0000 => format!("0x{value:016x}"),
        Some(value) => format!("0x{value:x}"),
    }
}

/// The registers now, each marked when it changed since `before` (the
/// previous stop). With no previous stop nothing is marked.
pub fn diff_registers(now: &[Register], before: Option<&[Register]>) -> Vec<ShownRegister> {
    now.iter()
        .map(|register| ShownRegister {
            name: register.name.clone(),
            text: register_text(register.value),
            changed: before
                .is_some_and(|before| before.iter().find(|old| old.name == register.name).is_none_or(|old| old.value != register.value)),
        })
        .collect()
}

/// One row of the Memory tab: an address, eight bytes, their text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRow {
    pub address: u64,
    /// Two hex digits each, and whether the byte is highlighted.
    pub bytes: Vec<(String, bool)>,
    /// Printable ASCII, `.` for anything else.
    pub text: String,
}

/// Every occurrence of `needle` in `haystack`, as byte ranges.
pub fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<std::ops::Range<usize>> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    haystack.windows(needle.len()).enumerate().filter(|(_, window)| *window == needle).map(|(at, _)| at..at + needle.len()).collect()
}

/// `memory` in rows of [`ROW_BYTES`], the bytes inside `highlight` (offsets
/// into `memory.bytes`) marked.
pub fn memory_rows(memory: &Memory, highlight: &[std::ops::Range<usize>]) -> Vec<MemoryRow> {
    memory
        .bytes
        .chunks(ROW_BYTES)
        .enumerate()
        .map(|(row, chunk)| {
            let base = row * ROW_BYTES;
            MemoryRow {
                address: memory.address.wrapping_add(base as u64),
                bytes: chunk
                    .iter()
                    .enumerate()
                    .map(|(at, byte)| (format!("{byte:02x}"), highlight.iter().any(|range| range.contains(&(base + at)))))
                    .collect(),
                text: chunk.iter().map(|&byte| if (0x20..0x7f).contains(&byte) { byte as char } else { '.' }).collect(),
            }
        })
        .collect()
}

/// What the Memory tab reads at: `base`, plus `offset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    pub base: Base,
    pub offset: i64,
}

/// An expression's base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    Address(u64),
    /// A register, or a variable of the pseudocode with a value seen live.
    Name(String),
}

impl Expression {
    /// `0x55d0c8a3e300`, `rsp`, `v1 + 0x100`, `rbp - 0x18`: a base, then
    /// at most one hexadecimal or decimal offset.
    pub fn parse(text: &str) -> Option<Expression> {
        let text = text.trim();
        let (base, offset) = match text.find(['+', '-']) {
            Some(at) => {
                let magnitude = number(text[at + 1..].trim())?;
                let magnitude = i64::try_from(magnitude).ok()?;
                (text[..at].trim(), if text.as_bytes()[at] == b'-' { -magnitude } else { magnitude })
            }
            None => (text, 0),
        };
        let base = if base.starts_with("0x") || base.starts_with("0X") {
            Base::Address(number(base)?)
        } else if !base.is_empty() && base.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            Base::Name(base.to_ascii_lowercase())
        } else {
            return None;
        };
        Some(Expression { base, offset })
    }

    /// The address, with `value` giving a name's value.
    pub fn address(&self, value: impl Fn(&str) -> Option<u64>) -> Option<u64> {
        let base = match &self.base {
            Base::Address(address) => *address,
            Base::Name(name) => value(name)?,
        };
        base.checked_add_signed(self.offset)
    }
}

fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

/// A function of the stored binary: its static entry, its end (exclusive)
/// and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extent {
    pub start: u64,
    pub end: u64,
    pub name: String,
}

/// One word of the stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackWord {
    pub address: u64,
    pub value: u64,
    /// Where the value points in the binary's code: `read_header+0x2c`
    /// (inferred: a code address on the stack is usually a return address,
    /// not always).
    pub symbol: Option<String>,
}

/// The stack from `memory` (read at the stack pointer) as words of
/// `width` bytes, each that points into one of `functions` (static
/// addresses, `extents` sorted by start) moved by `slide` named.
pub fn stack_words(memory: &Memory, width: usize, slide: Option<i128>, functions: &[Extent]) -> Vec<StackWord> {
    let width = width.clamp(1, 8);
    (0..memory.bytes.len() / width)
        .filter_map(|index| {
            let offset = index * width;
            let value = memory.word(offset, width)?;
            Some(StackWord {
                address: memory.address.wrapping_add(offset as u64),
                value,
                symbol: slide.and_then(|slide| symbolize(value, slide, functions)),
            })
        })
        .collect()
}

/// `name+0xN` for a run-time `value` inside one of `functions`.
pub fn symbolize(value: u64, slide: i128, functions: &[Extent]) -> Option<String> {
    let address = u64::try_from(i128::from(value) - slide).ok()?;
    let at = functions.partition_point(|function| function.start <= address).checked_sub(1)?;
    let function = &functions[at];
    (address < function.end).then(|| match address - function.start {
        0 => function.name.clone(),
        offset => format!("{}+0x{offset:x}", function.name),
    })
}

#[cfg(test)]
mod tests;
