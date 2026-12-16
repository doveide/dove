//! The Flow pane's words for data flow (B3): where a value comes from, in
//! one sentence ("rcx is the first parameter, unchanged from the start of
//! detect_encoding at 0x14000ca10."), and for each caller what it passes
//! and where that comes from ("returned by CommandLineToArgvW at
//! 0x14001b2c8"), read from `value_origin` and `caller_args` replies.
//!
//! Every source is the engine's inference from one function's lifted
//! code; only the instruction addresses are observed.

use serde_json::Value;

use super::common::{Status, hex, page_number, parse_address};
use super::text;

/// Where a value comes from, as the engine names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A constant: its value, and what it is the address of when it is one.
    Constant {
        value: String,
        string: Option<String>,
        wide: bool,
        symbol: Option<String>,
    },
    /// Parameter N of the function (1 is the first), in `place`.
    Parameter {
        index: u32,
        place: Option<String>,
    },
    /// A register as the function was entered.
    EntryRegister {
        register: String,
    },
    /// The value a call returned.
    CallResult {
        call: Option<u64>,
        callee: Option<String>,
    },
    /// Memory read and not followed further.
    Load {
        address: String,
        symbol: Option<String>,
        why: Option<String>,
    },
    /// An address in the function's own stack frame.
    StackAddress {
        offset: Option<String>,
    },
    Unknown {
        reason: Option<String>,
    },
}

/// One source with the instructions that make it and what it went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Traced {
    pub source: Source,
    /// The defining instructions, lowest first.
    pub at: Vec<u64>,
    /// What the value went through (`zero_extend`, `copy`…).
    pub via: Vec<String>,
}

fn label(value: &Value) -> Option<String> {
    value.as_str().map(text::label)
}

impl Traced {
    pub fn parse(source: &Value) -> Traced {
        let kind = source["kind"].as_str().unwrap_or("unknown");
        let source_kind = match kind {
            "constant" => Source::Constant {
                value: label(&source["value"]).or_else(|| source["value"].as_i64().map(|n| n.to_string())).unwrap_or_default(),
                string: label(&source["string"]),
                wide: source["string_encoding"].as_str().is_some_and(|encoding| encoding.starts_with("utf16")),
                symbol: label(&source["symbol"]).or_else(|| label(&source["function"])),
            },
            "parameter" => Source::Parameter {
                index: source["index"].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
                place: label(&source["place"]),
            },
            "entry_register" => Source::EntryRegister { register: label(&source["register"]).unwrap_or_default() },
            "call_result" => Source::CallResult {
                call: parse_address(&source["call_site"]),
                callee: match &source["callee"] {
                    Value::Object(_) => label(&source["callee"]["name"])
                        .or_else(|| parse_address(&source["callee"]["address"]).map(|address| format!("sub_{address:x}"))),
                    other => label(other),
                },
            },
            "load" => Source::Load {
                address: label(&source["address"]).unwrap_or_default(),
                symbol: label(&source["symbol"]),
                why: source["not_followed_because"].as_str().map(text::document),
            },
            "stack_address" => Source::StackAddress { offset: label(&source["offset_from_entry_sp"]) },
            _ => Source::Unknown { reason: label(&source["reason"]).map(|reason| reason.replace('_', " ")) },
        };
        let mut at: Vec<u64> = match &source["at"] {
            Value::Array(items) => items.iter().filter_map(parse_address).collect(),
            other => parse_address(other).into_iter().collect(),
        };
        at.sort_unstable();
        Traced {
            source: source_kind,
            at,
            via: source["via"].as_array().into_iter().flatten().filter_map(Value::as_str).map(text::label).collect(),
        }
    }

    /// Where Follow goes: the call that returned it, or the first
    /// instruction that makes it. None for a parameter (Expand instead).
    pub fn follow(&self) -> Option<u64> {
        match &self.source {
            Source::Parameter { .. } | Source::EntryRegister { .. } => None,
            Source::CallResult { call: Some(call), .. } => Some(*call),
            _ => self.at.first().copied(),
        }
    }

    /// The parameter a caller passes on, so the trace goes up a level.
    pub fn parameter(&self) -> Option<u32> {
        match self.source {
            Source::Parameter { index, .. } if index > 0 => Some(index),
            _ => None,
        }
    }

    /// What it is, after the arrow of a caller's row: "returned by
    /// CommandLineToArgvW at 0x14001b2c8", "its own first parameter".
    pub fn describe(&self) -> String {
        let at = || self.at.first().map(|at| format!(" at {}", hex(*at))).unwrap_or_default();
        match &self.source {
            Source::Constant { string: Some(string), wide, .. } => format!("the string {}\"{string}\"", if *wide { "L" } else { "" }),
            Source::Constant { symbol: Some(symbol), .. } => format!("the address of {symbol}"),
            Source::Constant { value, .. } => format!("the constant {value}"),
            Source::Parameter { index, .. } => format!("its own {} parameter", ordinal(*index)),
            Source::EntryRegister { register } => format!("{register} as it was entered"),
            Source::CallResult { call, callee } => {
                let callee = callee.clone().unwrap_or_else(|| "a call".to_owned());
                match call {
                    Some(call) => format!("returned by {callee} at {}", hex(*call)),
                    None => format!("returned by {callee}"),
                }
            }
            Source::Load { address, symbol: Some(symbol), .. } if !address.is_empty() => format!("read from {symbol} ({address}){}", at()),
            Source::Load { symbol: Some(symbol), .. } => format!("read from {symbol}{}", at()),
            Source::Load { address, .. } => format!("read from [{address}]{}", at()),
            Source::StackAddress { offset: Some(offset) } => format!("a buffer on its stack (sp {offset}){}", at()),
            Source::StackAddress { offset: None } => format!("a buffer on its stack{}", at()),
            Source::Unknown { reason: Some(reason) } => format!("not traced: {reason}"),
            Source::Unknown { reason: None } => "not traced further".to_owned(),
        }
    }

    /// The sentence of the "in this function" line: what `subject` is in
    /// `function` (its name) that starts at `entry`.
    pub fn sentence(&self, subject: &str, function: &str, entry: Option<u64>) -> String {
        let how = if self.via.is_empty() { "unchanged".to_owned() } else { format!("through {}", self.via.join(", ").replace('_', " ")) };
        let start = match entry {
            Some(entry) => format!("the start of {function} at {}", hex(entry)),
            None => format!("the start of {function}"),
        };
        let sentence = match &self.source {
            Source::Parameter { index, .. } => format!("{subject} is the {} parameter, {how} from {start}.", ordinal(*index)),
            Source::EntryRegister { register } => format!("{subject} is {register} as it was at {start}, {how}."),
            Source::Unknown { .. } => format!("Dove could not trace {subject}: {}.", self.describe().trim_start_matches("not traced: ")),
            _ => format!("{subject} is {}.", self.describe()),
        };
        // "the stored value is …" opens the line: a capital, as a sentence.
        // A name from the code (`rcx is …`, as the design writes it) keeps
        // its case.
        match sentence.strip_prefix("the ") {
            Some(rest) => format!("The {rest}"),
            None => sentence,
        }
    }
}

/// `first`, `second` … `tenth`, then `11th`.
pub fn ordinal(n: u32) -> String {
    const WORDS: [&str; 10] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
    match n {
        1..=10 => WORDS[n as usize - 1].to_owned(),
        n if n % 10 == 1 && n % 100 != 11 => format!("{n}st"),
        n if n % 10 == 2 && n % 100 != 12 => format!("{n}nd"),
        n if n % 10 == 3 && n % 100 != 13 => format!("{n}rd"),
        n => format!("{n}th"),
    }
}

/// A `value_origin` answer: the function and the sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub status: Status,
    pub function: Option<u64>,
    pub function_name: Option<String>,
    pub sources: Vec<Traced>,
    /// Why there is no answer.
    pub message: Option<String>,
}

impl Origin {
    pub fn parse(reply: &Value) -> Origin {
        let status = Status::parse(&reply["status"]);
        Origin {
            function: parse_address(&reply["function"]["address"]),
            function_name: label(&reply["function"]["name"]),
            sources: reply["sources"].as_array().into_iter().flatten().map(Traced::parse).collect(),
            message: (!status.has_answer() || reply["sources"].is_null()).then(|| label(&reply["message"])).flatten(),
            status,
        }
    }
}

/// One call site of `caller_args`: who calls, what it passes, from where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passed {
    pub site: u64,
    pub caller: Option<u64>,
    pub caller_name: Option<String>,
    /// The argument as the call's setup writes it (`rsp + 0x60`, `v4`).
    pub expression: String,
    pub sources: Vec<Traced>,
    pub status: Status,
}

impl Passed {
    /// What the row says after the arrow: its sources, joined.
    pub fn describe(&self) -> String {
        let words: Vec<String> = self.sources.iter().map(Traced::describe).collect();
        if words.is_empty() { "not traced".to_owned() } else { words.join(" or ") }
    }
}

/// One page of `caller_args`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassedPage {
    pub status: Status,
    pub rows: Vec<Passed>,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    pub message: Option<String>,
}

impl PassedPage {
    pub fn parse(reply: &Value) -> PassedPage {
        let status = Status::parse(&reply["status"]);
        let rows = reply["call_sites"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|site| {
                let sources: Vec<Traced> = site["sources"].as_array().into_iter().flatten().map(Traced::parse).collect();
                let expression = label(&site["expression"]).or_else(|| label(&site["place"])).unwrap_or_default();
                Some(Passed {
                    site: parse_address(&site["call_site"])?,
                    caller: parse_address(&site["caller"]["address"]),
                    caller_name: label(&site["caller"]["annotation"]["name"]).or_else(|| label(&site["caller"]["name"])),
                    expression,
                    sources,
                    status: site.get("status").map(Status::parse).unwrap_or_default(),
                })
            })
            .collect();
        PassedPage {
            rows,
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            message: (!status.has_answer()).then(|| label(&reply["message"])).flatten(),
            status,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_caller_row_says_where_its_argument_comes_from() {
        // A synthetic `caller_args` reply with the kinds the design's rows show.
        let page = PassedPage::parse(&json!({
            "status": "partial", "total": 3, "next_offset": null,
            "call_sites": [
                {"call_site": "0x18000127f", "caller": {"address": "0x180001140"}, "expression": "[0x18000b128]", "place": "rcx",
                 "sources": [{"kind": "load", "address": "0x18000b128", "not_followed_because": "no store precedes the load", "via": ["zero_extend"], "at": ["0x180001270"]}],
                 "status": "complete"},
                {"call_site": "0x18000d35e", "caller": {"address": "0x18000d2c0", "name": "sub_18000d2c0"}, "expression": "rcx",
                 "sources": [{"kind": "parameter", "index": 1, "place": "rcx"}]},
                {"call_site": "0x18001b31a", "caller": {"address": "0x18001b210"}, "expression": "v4",
                 "sources": [{"kind": "call_result", "call_site": "0x18001b2c8", "register": "rax",
                              "callee": {"address": "0x180030000", "name": "CommandLineToArgvW"}, "at": ["0x18001b2c8"]}]},
                {"caller": {"address": "0x1"}}
            ]
        }));
        assert_eq!(page.total, Some(3));
        assert_eq!(page.rows.len(), 3, "a row without its call site is dropped");
        let [load, parameter, call] = page.rows.as_slice() else { unreachable!() };
        assert_eq!(load.expression, "[0x18000b128]");
        assert_eq!(load.describe(), "read from [0x18000b128] at 0x180001270");
        assert_eq!(load.sources[0].follow(), Some(0x1_8000_1270));
        assert_eq!(parameter.describe(), "its own first parameter");
        assert_eq!(parameter.sources[0].parameter(), Some(1));
        assert_eq!(parameter.sources[0].follow(), None, "a parameter expands instead");
        assert_eq!(call.describe(), "returned by CommandLineToArgvW at 0x18001b2c8");
        assert_eq!(call.sources[0].follow(), Some(0x1_8001_b2c8));
    }

    #[test]
    fn the_origin_sentence_names_the_parameter_and_the_function() {
        let origin = Origin::parse(&json!({
            "status": "complete", "function": {"address": "0x18000ca10", "name": "detect_encoding"},
            "sources": [{"kind": "parameter", "index": 1, "place": "rcx"}]
        }));
        assert_eq!(origin.function, Some(0x1_8000_ca10));
        assert_eq!(
            origin.sources[0].sentence("rcx", "detect_encoding", origin.function),
            "rcx is the first parameter, unchanged from the start of detect_encoding at 0x18000ca10."
        );
        let constant =
            Traced::parse(&json!({"kind": "constant", "value": "0x1800298e8", "string": "UTF-8 with BOM", "string_encoding": "utf16"}));
        assert_eq!(constant.sentence("rdx", "f", None), "rdx is the string L\"UTF-8 with BOM\".");
        let unknown = Traced::parse(&json!({"kind": "unknown", "reason": "too_many_steps"}));
        assert_eq!(unknown.sentence("rax", "f", None), "Dove could not trace rax: too many steps.");
        let missing = Origin::parse(&json!({"status": "not_found", "message": "No indexed function contains this address."}));
        assert_eq!(missing.message.as_deref(), Some("No indexed function contains this address."));
    }

    #[test]
    fn ordinals_read_as_words_then_numbers() {
        assert_eq!(ordinal(1), "first");
        assert_eq!(ordinal(10), "tenth");
        assert_eq!(ordinal(11), "11th");
        assert_eq!(ordinal(21), "21st");
        assert_eq!(ordinal(32), "32nd");
    }
}
