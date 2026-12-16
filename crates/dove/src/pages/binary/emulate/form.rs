//! The Emulate tab's inputs, decided without a window: the function's
//! parameters read from its C (one row each, in the registers the C names
//! them by), the kind each starts as, what a field holds when its kind
//! changes, and the words under a run.

use std::time::Duration;

use dove_binary::wire::{
    decompile::PseudoLine,
    emulate::{ArgKind, ArgValue, Call, CallKind, Run, grouped, spaced_hex},
};

/// One parameter of the function, as its C declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// The C type (`LPCWSTR`, `uint32_t`).
    pub ty: String,
    /// The name, which the C gives as the register it arrives in (`rcx`).
    pub name: String,
}

impl Param {
    /// It holds an address: a `*` type or a Windows `LP…`/`P…` one.
    pub fn pointer(&self) -> bool {
        let ty = self.ty.trim();
        ty.contains('*') || ty.starts_with("LP") || (ty.starts_with('P') && ty.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()))
    }

    /// The kind a run starts it with: text for a string type, bytes for
    /// another pointer, a number otherwise.
    pub fn kind(&self) -> ArgKind {
        let ty = self.ty.to_ascii_uppercase();
        if !self.pointer() {
            ArgKind::Number
        } else if ty.contains("WSTR") || ty.contains("WCHAR") || ty.contains("WCH") {
            ArgKind::WideText
        } else if ty.contains("STR") || ty.contains("CHAR") || ty.contains("CCH") {
            ArgKind::Text
        } else {
            ArgKind::Bytes
        }
    }

    /// A field's first text for its kind.
    pub fn initial(&self) -> String {
        match self.kind() {
            ArgKind::Number => "0".to_owned(),
            ArgKind::Buffer => "16".to_owned(),
            _ => String::new(),
        }
    }
}

/// The parameters of the function the C declares: its first line that
/// starts a body at the left margin (`uint64_t f(LPCWSTR rcx, …) {`).
pub fn signature(lines: &[PseudoLine]) -> Option<Vec<Param>> {
    let line = lines.iter().map(PseudoLine::shown).find(|text| {
        !text.starts_with(char::is_whitespace) && !text.starts_with("//") && text.trim_end().ends_with('{') && text.contains('(')
    })?;
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    let inside = line.get(open + 1..close)?.trim();
    if inside.is_empty() || inside == "void" {
        return Some(Vec::new());
    }
    let mut params = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (at, c) in inside.char_indices().chain(std::iter::once((inside.len(), ','))) {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                let part = inside[start..at].trim();
                start = at + 1;
                let split = part.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
                let (ty, name) = part.split_at(split + 1);
                if name.is_empty() {
                    return None;
                }
                params.push(Param { ty: ty.trim().to_owned(), name: name.to_owned() });
            }
            _ => {}
        }
    }
    Some(params)
}

/// The field's text when its kind changes from what it holds: the same
/// bytes or text where they convert, else the text as it is.
pub fn convert(text: &str, from: ArgKind, to: ArgKind) -> String {
    let Ok(value) = from.parse(text) else {
        return text.to_owned();
    };
    let bytes = match &value {
        ArgValue::Bytes(bytes) => Some(bytes.clone()),
        ArgValue::Text(text) => Some(text.as_bytes().to_vec()),
        ArgValue::WideText(text) => Some(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        ArgValue::Number(_) | ArgValue::Buffer(_) => None,
    };
    match (to, bytes) {
        (ArgKind::Bytes, Some(bytes)) => spaced_hex(&bytes),
        (ArgKind::Text | ArgKind::WideText, Some(bytes)) => match &value {
            ArgValue::Text(text) | ArgValue::WideText(text) => text.clone(),
            _ => String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned()),
        },
        (ArgKind::Buffer, Some(bytes)) => bytes.len().max(1).to_string(),
        _ => text.to_owned(),
    }
}

/// A run's time as the design writes it: `0.01 s`.
pub fn seconds(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds < 10. { format!("{seconds:.2} s") } else { format!("{seconds:.1} s") }
}

/// The Ran fact: `1,204 instructions · 0.01 s`.
pub fn ran_words(run: &Run, elapsed: Duration) -> String {
    let noun = if run.instructions == 1 { "instruction" } else { "instructions" };
    format!("{} {noun} · {}", grouped(run.instructions), seconds(elapsed))
}

/// The Calls fact: the function's own calls in order, each once, marked
/// by how it was answered (`ReadFile (stub) · sub_180001100`).
pub fn calls_words(run: &Run) -> String {
    let mut words: Vec<String> = Vec::new();
    for call in run.calls.iter().filter(|call| call.caller_depth() == 0) {
        let word = call_word(call);
        if !words.contains(&word) {
            words.push(word);
        }
    }
    if words.is_empty() { "none".to_owned() } else { words.join(" · ") }
}

fn call_word(call: &Call) -> String {
    let callee = call.callee();
    match call.kind {
        CallKind::Emulated => callee,
        CallKind::Stub | CallKind::StubStop => format!("{callee} (stub)"),
        CallKind::Builtin => format!("{callee} (built-in)"),
        CallKind::Unknown => format!("{callee} (skipped)"),
        CallKind::Stopped => format!("{callee} (stopped)"),
        CallKind::Other(_) => callee,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn lines(texts: &[&str]) -> Vec<PseudoLine> {
        texts.iter().map(|text| PseudoLine::parse(&json!({"text": text})).0).collect()
    }

    #[test]
    fn the_parameters_come_from_the_c() {
        let params = signature(&lines(&["// assumes: microsoft_x64", "uint64_t to_wide(LPCCH rcx, uint32_t rdx) {", "}"])).unwrap();
        assert_eq!(params, [Param { ty: "LPCCH".into(), name: "rcx".into() }, Param { ty: "uint32_t".into(), name: "rdx".into() }]);
        assert_eq!((params[0].kind(), params[1].kind()), (ArgKind::Text, ArgKind::Number));
        let wide = signature(&lines(&["uint64_t open_input(LPCWSTR rcx) {"])).unwrap();
        assert_eq!(wide[0].kind(), ArgKind::WideText);
        let pointer = signature(&lines(&["uint64_t f(uint64_t *rcx, HANDLE rdx) {"])).unwrap();
        assert_eq!((pointer[0].name.as_str(), pointer[0].kind()), ("rcx", ArgKind::Bytes));
        assert_eq!((pointer[1].name.as_str(), pointer[1].kind()), ("rdx", ArgKind::Number));
        assert_eq!(signature(&lines(&["void f(void) {"])).unwrap(), []);
        assert!(signature(&lines(&["// nothing yet"])).is_none());
    }

    #[test]
    fn a_field_keeps_its_value_across_kinds() {
        assert_eq!(convert("hello é", ArgKind::Text, ArgKind::Bytes), "68 65 6c 6c 6f 20 c3 a9");
        assert_eq!(convert("68 65 6c 6c 6f 20 c3 a9", ArgKind::Bytes, ArgKind::Text), "hello é");
        assert_eq!(convert("hi", ArgKind::WideText, ArgKind::Bytes), "68 00 69 00");
        assert_eq!(convert("ff fe", ArgKind::Bytes, ArgKind::Buffer), "2");
        assert_eq!(convert("8", ArgKind::Number, ArgKind::Bytes), "8");
        assert_eq!(convert("zz", ArgKind::Bytes, ArgKind::Text), "zz");
    }

    #[test]
    fn a_run_reads_as_the_design_writes_it() {
        let run = Run::parse(&json!({"status": "complete", "stop": {"reason": "returned"}, "instructions": 1204,
            "calls": {"rows": [
                {"at": "0x10", "target": "0x9000", "kind": "stub", "depth": 0, "name": "lookup", "returned": "0x0"},
                {"at": "0x20", "target": "0x180001100", "kind": "emulated", "depth": 1},
                {"at": "0x8000", "target": "0x9100", "kind": "stub", "depth": 1, "name": "MultiByteToWideChar", "returned": "0x7"},
                {"at": "0x30", "target": "0x180001100", "kind": "emulated", "depth": 1}
            ], "total": 4}}));
        assert_eq!(ran_words(&run, Duration::from_millis(9)), "1,204 instructions · 0.01 s");
        assert_eq!(calls_words(&run), "lookup (stub) · sub_180001100");
        assert_eq!(seconds(Duration::from_secs(12)), "12.0 s");
    }
}
