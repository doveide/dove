//! Data flow: where a value comes from (`value_origin`), where it goes
//! (`value_uses`) and what each caller passes as an argument
//! (`caller_args`). A reply becomes a [`FlowPage`] of [`FlowRow`]s, each
//! with the instructions to highlight.
//!
//! Every source, use and call site is inferred by the engine from one
//! function's lifted code; only instruction addresses and string bytes are
//! observed. The replies say so (`inferred`, `limits`), and the view
//! repeats it.

use serde_json::{Value, json};

use super::common::{BinaryRef, PREPARE_BUDGET_MS, Status, hex, page_number, parse_address, reply_message, string_list};
use super::text;

/// Uses per `value_uses` page (the most the tool accepts).
pub const USES_PAGE: usize = 256;
/// Call sites per `caller_args` page (the most the tool accepts).
pub const CALLERS_PAGE: usize = 32;
/// The highest argument number the tools accept.
pub const MAX_ARG: u32 = 32;

/// What `value_origin` traces back from an instruction.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum What {
    /// Argument N of the call (1 is the first).
    Arg(u32),
    /// The destination of the call.
    Target,
    /// The returned value (at every return when the instruction is not one).
    Return,
    /// The value the instruction stores.
    Store,
    /// Where it stores.
    StoreAddress,
    /// A register as the instruction reads it.
    Register(String),
}

impl What {
    /// The `what` argument: `arg:N`, `target`, `return`, `store`,
    /// `store-address` or `reg:NAME`.
    pub fn wire(&self) -> String {
        match self {
            What::Arg(n) => format!("arg:{}", (*n).clamp(1, MAX_ARG)),
            What::Target => "target".into(),
            What::Return => "return".into(),
            What::Store => "store".into(),
            What::StoreAddress => "store-address".into(),
            What::Register(name) => format!("reg:{}", name.trim().to_ascii_lowercase()),
        }
    }

    /// The `what` text a person typed or the engine wrote; `None` when it
    /// is none of the forms the tool takes.
    pub fn parse(what: &str) -> Option<What> {
        let what = what.trim();
        if let Some(n) = what.strip_prefix("arg:") {
            return n.parse().ok().filter(|n| (1..=MAX_ARG).contains(n)).map(What::Arg);
        }
        if let Some(name) = what.strip_prefix("reg:") {
            let valid = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            return valid.then(|| What::Register(name.to_ascii_lowercase()));
        }
        match what {
            "target" => Some(What::Target),
            "return" => Some(What::Return),
            "store" => Some(What::Store),
            "store-address" => Some(What::StoreAddress),
            _ => None,
        }
    }

    /// The picker's words.
    pub fn label(&self) -> String {
        match self {
            What::Arg(n) => format!("Argument {n}"),
            What::Target => "Call target".into(),
            What::Return => "Return value".into(),
            What::Store => "Stored value".into(),
            What::StoreAddress => "Store address".into(),
            What::Register(name) => format!("Register {name}"),
        }
    }
}

/// One data-flow question.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FlowQuestion {
    /// `value_origin`: where `what` at the instruction `at` comes from.
    Origin { at: u64, what: What },
    /// `value_uses`: where `what` (`param:N`, `result`) at `at` goes.
    Uses { at: u64, what: String },
    /// `caller_args`: what each direct caller of `function` passes as
    /// argument `arg` (1 is the first).
    Callers { function: u64, arg: u32 },
}

impl FlowQuestion {
    pub fn tool(&self) -> &'static str {
        match self {
            FlowQuestion::Origin { .. } => "value_origin",
            FlowQuestion::Uses { .. } => "value_uses",
            FlowQuestion::Callers { .. } => "caller_args",
        }
    }

    /// Whether the answer comes in pages.
    pub fn paged(&self) -> bool {
        !matches!(self, FlowQuestion::Origin { .. })
    }

    /// The tool's arguments for the page at `offset`, with full detail so
    /// each source names the instructions that define it.
    pub fn arguments(&self, binary: &BinaryRef, offset: usize) -> Value {
        let mut arguments = match self {
            FlowQuestion::Origin { at, what } => json!({
                "at": hex(*at),
                "what": what.wire(),
                "detail": "full",
                "budget_ms": PREPARE_BUDGET_MS,
            }),
            FlowQuestion::Uses { at, what } => json!({
                "at": hex(*at),
                "what": what,
                "offset": offset,
                "limit": USES_PAGE,
                "detail": "full",
                "budget_ms": PREPARE_BUDGET_MS,
            }),
            FlowQuestion::Callers { function, arg } => json!({
                "address": hex(*function),
                "arg": (*arg).clamp(1, MAX_ARG),
                "offset": offset,
                "limit": CALLERS_PAGE,
                "detail": "full",
                "budget_ms": PREPARE_BUDGET_MS,
            }),
        };
        binary.insert(&mut arguments);
        arguments
    }
}

/// What a row of a flow answer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowKind {
    // Sources (`value_origin`, and a caller's argument).
    Constant,
    /// Parameter N of the function (1 is the first).
    Parameter(u32),
    EntryRegister,
    CallResult,
    Load,
    StackAddress,
    Unknown,
    // Uses (`value_uses`).
    /// Passed as argument N of a call.
    CallArgument(u32),
    CallTarget,
    StoreValue,
    StoreAddress,
    LoadAddress,
    Compare,
    BranchCondition,
    Return,
    /// A call site of `caller_args`.
    CallSite,
    /// A kind this build does not know, as the engine names it.
    Other(String),
}

impl FlowKind {
    fn parse(kind: &str, number: Option<u32>) -> FlowKind {
        match kind {
            "constant" => FlowKind::Constant,
            "parameter" => FlowKind::Parameter(number.unwrap_or(0)),
            "entry_register" => FlowKind::EntryRegister,
            "call_result" => FlowKind::CallResult,
            "load" => FlowKind::Load,
            "stack_address" => FlowKind::StackAddress,
            "unknown" => FlowKind::Unknown,
            "call_argument" => FlowKind::CallArgument(number.unwrap_or(0)),
            "call_target" => FlowKind::CallTarget,
            "store_value" => FlowKind::StoreValue,
            "store_address" => FlowKind::StoreAddress,
            "load_address" => FlowKind::LoadAddress,
            "compare" => FlowKind::Compare,
            "branch_condition" => FlowKind::BranchCondition,
            "return" => FlowKind::Return,
            other => FlowKind::Other(text::label(other)),
        }
    }

    /// The Kind cell, in sentence case.
    pub fn label(&self) -> String {
        match self {
            FlowKind::Constant => "Constant".into(),
            FlowKind::Parameter(0) => "Parameter".into(),
            FlowKind::Parameter(n) => format!("Parameter {n}"),
            FlowKind::EntryRegister => "Entry register".into(),
            FlowKind::CallResult => "Call result".into(),
            FlowKind::Load => "Load".into(),
            FlowKind::StackAddress => "Stack address".into(),
            FlowKind::Unknown => "Unknown".into(),
            FlowKind::CallArgument(0) => "Argument".into(),
            FlowKind::CallArgument(n) => format!("Argument {n}"),
            FlowKind::CallTarget => "Call target".into(),
            FlowKind::StoreValue => "Stored".into(),
            FlowKind::StoreAddress => "Store address".into(),
            FlowKind::LoadAddress => "Load address".into(),
            FlowKind::Compare => "Compare".into(),
            FlowKind::BranchCondition => "Branch".into(),
            FlowKind::Return => "Return".into(),
            FlowKind::CallSite => "Call site".into(),
            FlowKind::Other(kind) => sentence_case(&kind.replace('_', " ")),
        }
    }

    /// What the kind means, for a tooltip.
    pub fn describe(&self) -> &'static str {
        match self {
            FlowKind::Constant => "A constant the code builds (inferred)",
            FlowKind::Parameter(_) => "A parameter of the function: its callers pass it (inferred from the calling convention)",
            FlowKind::EntryRegister => "A register as the function was entered (inferred)",
            FlowKind::CallResult => "The result of a call (inferred)",
            FlowKind::Load => "A value read from memory that was not followed further (inferred)",
            FlowKind::StackAddress => "An address in the function's stack frame (inferred)",
            FlowKind::Unknown => "Dove could not trace the value further",
            FlowKind::CallArgument(_) => "Passed to a call (inferred)",
            FlowKind::CallTarget => "Called through (inferred)",
            FlowKind::StoreValue => "Stored to memory; not followed further (inferred)",
            FlowKind::StoreAddress => "Used as the address of a store (inferred)",
            FlowKind::LoadAddress => "Used as the address of a load (inferred)",
            FlowKind::Compare => "Compared (inferred)",
            FlowKind::BranchCondition => "Decides a branch (inferred)",
            FlowKind::Return => "Returned (inferred)",
            FlowKind::CallSite => "A direct call that passes the argument (inferred)",
            FlowKind::Other(_) => "As the engine names it (inferred)",
        }
    }

    /// The parameter number when the trace ends at a parameter, so the
    /// callers can continue it.
    pub fn parameter(&self) -> Option<u32> {
        match self {
            FlowKind::Parameter(n) if *n > 0 => Some(*n),
            _ => None,
        }
    }
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// One row of a flow answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowRow {
    pub kind: Option<FlowKind>,
    /// The instruction the row stands for: where a click goes.
    pub site: Option<u64>,
    /// The function holding the site.
    pub function: Option<u64>,
    /// The engine's name for that function, when it gives one.
    pub function_name: Option<String>,
    /// The Value cell: a constant, an expression, a callee.
    pub value: String,
    /// More for a tooltip: why a load was not followed, notes.
    pub note: Option<String>,
    /// Instructions to highlight: the site and the ones that define the
    /// value, in address order for call sites.
    pub marks: Vec<u64>,
    /// A call site's own status (`caller_args`).
    pub status: Option<Status>,
    /// The engine's confidence in a call site (`caller_args`).
    pub confidence: Option<String>,
}

impl FlowRow {
    pub fn kind_label(&self) -> String {
        self.kind.as_ref().map_or_else(|| "Value".into(), FlowKind::label)
    }

    /// The function column: its name or `sub_<start>`.
    pub fn function_label(&self) -> Option<String> {
        self.function_name.clone().or_else(|| self.function.map(|start| format!("sub_{start:x}")))
    }
}

/// One page of a flow answer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlowPage {
    pub status: Status,
    pub rows: Vec<FlowRow>,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    /// The function asked about (`function` of the reply, `subject` of
    /// `caller_args`).
    pub function: Option<u64>,
    /// Where the value lives (`place`, a register).
    pub place: Option<String>,
    pub partial_reasons: Vec<String>,
    /// What the engine says is inferred.
    pub inferred: Option<String>,
    /// The engine's notes, limits and assumptions.
    pub notes: Vec<String>,
    /// Why there is no answer (not found, unsupported, failed, preparing).
    pub message: Option<String>,
}

fn addresses(value: &Value) -> Vec<u64> {
    match value {
        Value::Array(items) => items.iter().filter_map(parse_address).collect(),
        other => parse_address(other).into_iter().collect(),
    }
}

fn number(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// A callee as the replies name it: `{address, name}`, a name, or an
/// address.
fn callee_name(value: &Value) -> Option<String> {
    match value {
        Value::Object(_) => {
            value["name"].as_str().map(text::label).or_else(|| parse_address(&value["address"]).map(|address| format!("sub_{address:x}")))
        }
        Value::String(name) => Some(text::label(name)),
        _ => None,
    }
}

fn label_of(value: &Value) -> Option<String> {
    value.as_str().map(text::label)
}

/// The Value cell of a source.
fn source_value(source: &Value) -> String {
    match source["kind"].as_str().unwrap_or_default() {
        "constant" => {
            let value = label_of(&source["value"]).or_else(|| source["value"].as_i64().map(|n| n.to_string())).unwrap_or_default();
            let named = label_of(&source["string"])
                .map(|string| format!("\u{201c}{string}\u{201d}"))
                .or_else(|| label_of(&source["symbol"]))
                .or_else(|| callee_name(&source["function"]));
            match named {
                Some(named) if !value.is_empty() => format!("{value} {named}"),
                Some(named) => named,
                None => value,
            }
        }
        "parameter" | "entry_register" => label_of(&source["place"]).or_else(|| label_of(&source["register"])).unwrap_or_default(),
        "call_result" => match callee_name(&source["callee"]) {
            Some(callee) => format!("{callee}()"),
            None => "a call".into(),
        },
        "load" | "stack_address" => label_of(&source["address"])
            .or_else(|| label_of(&source["expression"]))
            .map(|address| format!("[{address}]"))
            .unwrap_or_default(),
        "unknown" => label_of(&source["reason"]).unwrap_or_else(|| "not traced".into()),
        _ => label_of(&source["value"]).or_else(|| label_of(&source["address"])).unwrap_or_default(),
    }
}

/// A source of `value_origin` (or of a caller's argument) in `function`.
fn source_row(source: &Value, function: Option<u64>) -> FlowRow {
    let kind = FlowKind::parse(source["kind"].as_str().unwrap_or("unknown"), number(&source["index"]));
    let mut marks = addresses(&source["at"]);
    let call_site = parse_address(&source["call_site"]);
    if let Some(site) = call_site
        && !marks.contains(&site)
    {
        marks.push(site);
    }
    // A parameter has no instruction here: its row stands for the entry.
    let entry = if kind.parameter().is_some() { function } else { None };
    let site = call_site.or_else(|| marks.first().copied()).or(entry);
    let mut notes = Vec::new();
    if let Some(why) = source["not_followed_because"].as_str() {
        notes.push(format!("Not followed: {}", text::document(why)));
    }
    let via = string_list(&source["via"]);
    if !via.is_empty() {
        notes.push(format!("Through {}", via.join(", ").replace('_', " ")));
    }
    FlowRow {
        kind: Some(kind),
        site,
        function,
        value: source_value(source),
        note: (!notes.is_empty()).then(|| notes.join("\n")),
        marks,
        ..FlowRow::default()
    }
}

/// A use of `value_uses` in `function`.
fn use_row(item: &Value, function: Option<u64>) -> FlowRow {
    let kind = FlowKind::parse(item["kind"].as_str().unwrap_or("unknown"), number(&item["argument"]));
    let site = parse_address(&item["at"]);
    let note_text = || label_of(&item["note"]).unwrap_or_default();
    let value = match &kind {
        FlowKind::CallArgument(_) | FlowKind::CallTarget => {
            callee_name(&item["callee"]).map(|callee| format!("{callee}()")).unwrap_or_default()
        }
        FlowKind::Compare => match label_of(&item["constant"]).or_else(|| item["constant"].as_i64().map(|n| n.to_string())) {
            Some(constant) => format!("with {constant}"),
            None => note_text(),
        },
        _ => note_text(),
    };
    let mut notes = Vec::new();
    if item["derived"].as_bool() == Some(true) {
        notes.push("A value computed from the one asked about".to_owned());
    }
    if item["recovered"].as_bool() == Some(false) {
        notes.push("The register holds the value at the call, but the call's recovered arguments do not include it".to_owned());
    }
    FlowRow {
        kind: Some(kind),
        site,
        function,
        value,
        note: (!notes.is_empty()).then(|| notes.join("\n")),
        marks: site.into_iter().collect(),
        ..FlowRow::default()
    }
}

/// A call site of `caller_args`: the caller, the call and what it passes.
fn call_site_row(site: &Value) -> FlowRow {
    let call = parse_address(&site["call_site"]);
    let caller = parse_address(&site["caller"]["address"]);
    let sources: Vec<FlowRow> =
        site["sources"].as_array().map(|sources| sources.iter().map(|source| source_row(source, caller)).collect()).unwrap_or_default();
    // The defining instructions first, then the call: the argument setup
    // reads top-down as the listing does.
    let mut marks = addresses(&site["defined_at"]);
    for mark in sources.iter().flat_map(|source| &source.marks).chain(&call) {
        if !marks.contains(mark) {
            marks.push(*mark);
        }
    }
    marks.sort_unstable();
    let value = match sources.as_slice() {
        [only] if !only.value.is_empty() => only.value.clone(),
        _ => label_of(&site["expression"]).unwrap_or_default(),
    };
    let mut notes: Vec<String> = sources
        .iter()
        .map(|source| match &source.note {
            Some(note) => format!("{}: {} ({note})", source.kind_label(), source.value),
            None => format!("{}: {}", source.kind_label(), source.value),
        })
        .collect();
    if let Some(place) = site["place"].as_str() {
        notes.insert(0, format!("Passed in {}", text::label(place)));
    }
    notes.extend(string_list(&site["notes"]));
    let via = site["via"].as_str().filter(|via| *via != "call");
    FlowRow {
        kind: Some(match via {
            Some(via) => FlowKind::Other(format!("call site ({})", text::label(via).replace('_', " "))),
            None => FlowKind::CallSite,
        }),
        site: call,
        function: caller,
        function_name: label_of(&site["caller"]["name"]),
        value,
        note: (!notes.is_empty()).then(|| notes.join("\n")),
        marks,
        status: site.get("status").map(Status::parse),
        confidence: label_of(&site["confidence"]),
    }
}

impl FlowPage {
    /// One reply of `question`'s tool.
    pub fn parse(question: &FlowQuestion, reply: &Value) -> FlowPage {
        let status = Status::parse(&reply["status"]);
        let function =
            parse_address(&reply["function"]["address"]).or_else(|| parse_address(&reply["subject"]["address"])).or(match question {
                FlowQuestion::Callers { function, .. } => Some(*function),
                _ => None,
            });
        let rows = match question {
            FlowQuestion::Origin { .. } => {
                reply["sources"].as_array().map(|sources| sources.iter().map(|source| source_row(source, function)).collect())
            }
            FlowQuestion::Uses { .. } => reply["uses"].as_array().map(|uses| uses.iter().map(|item| use_row(item, function)).collect()),
            FlowQuestion::Callers { .. } => reply["call_sites"].as_array().map(|sites| sites.iter().map(call_site_row).collect()),
        };
        let mut notes = Vec::new();
        for key in ["note", "limits"] {
            if let Some(note) = reply[key].as_str() {
                notes.push(text::document(note));
            }
        }
        notes.extend(string_list(&reply["notes"]));
        notes.extend(string_list(&reply["assumptions"]));
        let inferred = match &reply["inferred"] {
            Value::String(inferred) => Some(text::document(inferred)),
            Value::Array(_) => Some(format!("Inferred: {}.", string_list(&reply["inferred"]).join(", ").replace('_', " "))),
            _ => None,
        };
        // An answer without its rows key is malformed: say so, never show
        // it as an empty list.
        let message = if !status.has_answer() {
            Some(reply_message(reply, status.label()))
        } else if rows.is_none() {
            Some(reply_message(reply, "The reply has no rows."))
        } else {
            reply["message"].as_str().map(text::label)
        };
        FlowPage {
            status,
            rows: rows.unwrap_or_default(),
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            function,
            place: label_of(&reply["place"]),
            partial_reasons: super::common::partial_reasons(reply),
            inferred,
            notes,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    fn binary() -> BinaryRef {
        BinaryRef::Id(ID.into())
    }

    #[test]
    fn what_reads_and_writes_every_form_the_tool_takes() {
        for (text, what) in [
            ("arg:2", What::Arg(2)),
            ("target", What::Target),
            ("return", What::Return),
            ("store", What::Store),
            ("store-address", What::StoreAddress),
            ("reg:RDI", What::Register("rdi".into())),
        ] {
            let parsed = What::parse(text).unwrap();
            assert_eq!(parsed, what);
            assert_eq!(What::parse(&parsed.wire()), Some(parsed));
        }
        // The engine refuses a bare register (the recorded failure).
        for refused in ["rcx", "arg:0", "arg:33", "reg:", "reg:r d", "store_address"] {
            assert_eq!(What::parse(refused), None, "{refused}");
        }
    }

    #[test]
    fn each_question_asks_its_tool_with_full_detail() {
        let origin = FlowQuestion::Origin { at: 0x1_4000_5566, what: What::Arg(1) };
        assert_eq!(origin.tool(), "value_origin");
        assert!(!origin.paged());
        assert_eq!(
            origin.arguments(&binary(), 0),
            json!({"binary_id": ID, "at": "0x140005566", "what": "arg:1", "detail": "full", "budget_ms": PREPARE_BUDGET_MS})
        );
        let callers = FlowQuestion::Callers { function: 0x1_4000_5384, arg: 99 };
        let arguments = callers.arguments(&binary(), 32);
        assert_eq!(callers.tool(), "caller_args");
        assert_eq!(arguments["address"], "0x140005384");
        assert_eq!(arguments["arg"], MAX_ARG, "clamped to what the tool takes");
        assert_eq!(arguments["offset"], 32);
        assert_eq!(arguments["limit"], CALLERS_PAGE);
    }

    #[test]
    fn caller_args_name_the_caller_the_site_and_the_value() {
        // `caller_args` of findstr's main, argument 1.
        let question = FlowQuestion::Callers { function: 0x1_4000_5384, arg: 1 };
        let reply = json!({
            "status": "partial",
            "partial_reasons": ["the function or reference index is partial: call sites may be missing"],
            "subject": {"address": "0x140005384"},
            "total": 1,
            "next_offset": null,
            "inferred": "The function boundary, graph, lifted semantics, calling convention, argument counts, and every source and use are inferred.",
            "limits": "One function at a time.",
            "note": "One row per direct call site.",
            "call_sites": [{
                "call_site": "0x14000127f",
                "caller": {"address": "0x140001140"},
                "confidence": "medium",
                "expression": "[0x14000b128]",
                "place": "rcx",
                "sources": [{"address": "0x14000b128", "kind": "load",
                             "not_followed_because": "no store in this function precedes the load",
                             "via": ["zero_extend"]}],
                "status": "complete",
                "via": "call"
            }]
        });
        let page = FlowPage::parse(&question, &reply);
        assert_eq!(page.status, Status::Partial);
        assert_eq!(page.function, Some(0x1_4000_5384));
        assert_eq!(page.total, Some(1));
        assert_eq!(page.partial_reasons, ["the function or reference index is partial: call sites may be missing"]);
        assert!(page.inferred.as_deref().unwrap().starts_with("The function boundary"));
        assert_eq!(page.notes, ["One row per direct call site.", "One function at a time."]);
        assert_eq!(page.message, None);
        let row = &page.rows[0];
        assert_eq!(row.kind, Some(FlowKind::CallSite));
        assert_eq!(row.site, Some(0x1_4000_127f));
        assert_eq!(row.function_label().as_deref(), Some("sub_140001140"));
        assert_eq!(row.value, "[0x14000b128]");
        assert_eq!(row.confidence.as_deref(), Some("medium"));
        assert_eq!(row.status, Some(Status::Complete));
        let note = row.note.as_deref().unwrap();
        assert!(note.starts_with("Passed in rcx\nLoad: [0x14000b128] (Not followed:"), "{note}");
        assert!(note.contains("Through zero extend"), "{note}");
    }

    #[test]
    fn origin_sources_name_their_defining_instructions() {
        let question = FlowQuestion::Origin { at: 0x1_0000_2440, what: What::Store };
        let reply = json!({
            "status": "complete",
            "function": {"address": "0x100002404"},
            "inferred": ["sources"],
            "sources": [
                {"index": 2, "kind": "parameter", "place": "x1"},
                {"at": ["0x100002444", "0x100002448"], "kind": "constant", "string": "%*ju ", "value": "0x100004b6d"},
                {"at": ["0x100001740"], "call_site": "0x100001740",
                 "callee": {"address": "0x1000044d8", "name": "fts_children"}, "kind": "call_result"},
                {"kind": "unknown"}
            ]
        });
        let page = FlowPage::parse(&question, &reply);
        assert_eq!(page.inferred.as_deref(), Some("Inferred: sources."));
        let [parameter, constant, call, unknown] = page.rows.as_slice() else { panic!("{:?}", page.rows) };
        assert_eq!(parameter.kind_label(), "Parameter 2");
        assert_eq!(parameter.kind.as_ref().and_then(FlowKind::parameter), Some(2));
        assert_eq!(parameter.site, Some(0x1_0000_2404), "a parameter stands for the entry");
        assert_eq!(constant.value, "0x100004b6d \u{201c}%*ju \u{201d}");
        assert_eq!(constant.marks, [0x1_0000_2444, 0x1_0000_2448]);
        assert_eq!(call.value, "fts_children()");
        assert_eq!(unknown.value, "not traced");
        assert_eq!(unknown.site, None);
    }

    #[test]
    fn refusals_and_malformed_replies_say_why() {
        let question = FlowQuestion::Origin { at: 0x10, what: What::Register("x1".into()) };
        let page = FlowPage::parse(
            &question,
            &json!({"status": "failed", "message": "what must be arg:N, target, return, store, store-address or reg:NAME"}),
        );
        assert_eq!(page.status, Status::Failed);
        assert!(page.rows.is_empty());
        assert!(page.message.as_deref().unwrap().starts_with("what must be"));
        let page = FlowPage::parse(&question, &json!({"status": "complete"}));
        assert_eq!(page.message.as_deref(), Some("The reply has no rows."));
    }
}
