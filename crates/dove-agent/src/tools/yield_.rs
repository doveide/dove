//! `yield`: how a subagent hands its work back to the agent that started
//! it. Added to subagents only ([`YieldTool::new`] in the registry).
//!
//! An agent definition (or the task) may give an output schema: it becomes
//! the schema of the `result` parameter, so the model sees it in the tool
//! itself, and results are checked against it here ([`check`]).

use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, util};

pub const NAME: &str = "yield";

/// What a call hands in, as the chat shows it: its `result` (JSON
/// pretty-printed), or why it can't be done (`failed`), needs no work
/// (`nothing`) or is declined (`declined`); empty when its last message is
/// the answer (`{}`, or a `part` without `result`).
pub fn handed_in(args: &Json) -> String {
    let field = |key: &str| args.get(key).filter(|value| !value.is_null());
    if let Some(why) = nothing(args) {
        return nothing_to_do(why);
    }
    if let Some(why) = said(args, "declined") {
        return format!("Declined: {why}");
    }
    match field("failed").or_else(|| field("result")) {
        Some(Json::String(text)) => text.trim().to_owned(),
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_default(),
        None => String::new(),
    }
}

/// Why the assignment calls for no work, when the call says so.
fn nothing(args: &Json) -> Option<&str> {
    said(args, "nothing")
}

/// The text of argument `key`, unless it is blank.
fn said<'a>(args: &'a Json, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Json::as_str).map(str::trim).filter(|why| !why.is_empty())
}

/// The loose ends a call leaves for someone else (`open`), or what is
/// wrong with them.
pub(crate) fn loose_ends(args: &Json) -> Result<Vec<String>, String> {
    let items = match args.get("open") {
        None | Some(Json::Null) => return Ok(Vec::new()),
        Some(Json::Array(items)) => items.iter().collect(),
        Some(one) => vec![one],
    };
    let texts: Option<Vec<&str>> = items.into_iter().map(Json::as_str).collect();
    let texts = texts.ok_or("`open` must be a list of texts, e.g. [\"src/parse.rs: the empty input isn't tested\"].")?;
    Ok(texts.into_iter().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned).collect())
}

/// The result of an agent that declined its assignment, for its parent.
pub(crate) fn declined(why: &str) -> String {
    format!(
        "Declined: {why}\n\nLeave this one to the user: tell them what was declined and why, and don't start it again, in other \
         words or on another model, unless they ask for it. The rest of the work can go on."
    )
}

const NOTHING: &str = "Nothing to do:";

/// The result of an agent that had nothing to do.
pub(crate) fn nothing_to_do(why: &str) -> String {
    format!("{NOTHING} {why}")
}

/// For the chat's own agent at the start of a flow, which has no `yield`:
/// how it says the same.
pub(crate) const ENTRY_IDLE: &str = "When you finish, the next steps of the user's flow run on your answer. When there is \
nothing for them to work on, start your answer with `Nothing to do:` and why: they are then left out.";

/// Whether the answer of a flow's first agent says so ([`ENTRY_IDLE`]).
pub(crate) fn said_nothing_to_do(answer: &str) -> bool {
    answer.trim_start().starts_with(NOTHING)
}

/// What a call handed in.
#[derive(Clone, Debug, PartialEq)]
pub enum Yielded {
    /// The answer (`result`).
    Data(Json),
    /// The assignment can't be done (`failed`).
    Error(String),
    /// The assignment calls for no work (`nothing`: why).
    Nothing(String),
    /// The agent won't do the assignment (`declined`: why).
    Declined(String),
    /// `{}` without a schema: the last assistant message is the answer.
    LastTurn,
    /// A piece handed in early (`part`); `data: None` takes the last
    /// assistant message. Doesn't end the agent.
    Section { labels: Vec<String>, data: Option<Json> },
}

const DESCRIPTION: &str = "Hand your work back to the agent that started you. A call with `result`, \
`failed`, `nothing` or `declined` ends your assignment.\n\n\
- `result`: your answer. If this parameter has a schema, match it exactly and send JSON, not JSON \
inside a string; otherwise text or JSON.\n\
- `failed`: instead of a result, the obstacle that ends the assignment, and the attempts it \
defeated.\n\
- `nothing`: instead of a result, why the assignment calls for no work: there is nothing to work on, \
or it is already done. The steps that would follow yours in a flow are then left out. Work you did that \
found nothing is a `result`.\n\
- `declined`: instead of a result, why you won't do the assignment, when you judge that you shouldn't. The user \
then decides about it.\n\
- `open`: beside any of these, the loose ends someone should still pick up: what you left undone or \
unchecked, a problem you found outside your assignment. One line each, with the file; each becomes an open item \
on the team's board. Leave out what needs nobody.\n\
- `part`: labels for a piece of a long answer handed in early, with the piece in `result` (or your \
last message when `result` is left out). You keep working after it.\n\
- `{}`: only when `result` has no schema. The answer is then your last message as it stands, so \
that message must hold all of it.\n\n\
Example: {\"result\": {\"summary\": \"Fixed the off-by-one in the parser\", \"files\": [\"src/parse.rs\"]}}\n\n\
Avoid putting the answer's fields next to `result` instead of inside it.";

/// Most schema problems one refusal lists: the first few show what is
/// wrong with the shape; a longer list mostly repeats one mistake.
const MAX_PROBLEMS: usize = 5;

/// Longest string value quoted in a problem, in characters.
const SHOWN_CHARS: usize = 40;

pub struct YieldTool {
    /// The output schema: what `result` must match.
    schema: Option<Json>,
}

impl YieldTool {
    pub fn new(schema: Option<Json>) -> Self {
        Self { schema }
    }

    fn parameters(&self) -> Json {
        let mut result = self.schema.clone().unwrap_or_else(|| json!({}));
        if let Some(object) = result.as_object_mut()
            && !object.contains_key("description")
        {
            let says = match self.schema {
                Some(_) => "Your answer, matching this schema.",
                None => "Your answer: text or JSON.",
            };
            object.insert("description".into(), says.into());
        }
        json!({
            "type": "object",
            "properties": {
                "result": result,
                "failed": {
                    "type": "string",
                    "description": "The obstacle that ends the assignment, and the attempts it defeated.",
                },
                "nothing": {
                    "type": "string",
                    "description": "Why the assignment calls for no work.",
                },
                "declined": {
                    "type": "string",
                    "description": "Why you won't do the assignment.",
                },
                "open": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Loose ends for the team's board, one line each.",
                },
                "part": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Labels for a piece handed in early (one label works too); you keep working.",
                },
            },
        })
    }

    /// What the call hands in, or why it is refused (saying what to send).
    fn take(&self, args: &Json) -> Result<(Yielded, String), String> {
        let empty = serde_json::Map::new();
        let object = match args {
            Json::Null => &empty,
            Json::Object(object) => object,
            _ => return Err("Send an object, e.g. {\"result\": \"…\"}.".into()),
        };
        if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "result" | "failed" | "nothing" | "declined" | "open" | "part"))
        {
            return Err(match key.as_str() {
                "data" => "Unknown argument `data`: send your answer as `result`.".into(),
                "error" => "Unknown argument `error`: send why it can't be done as `failed`.".into(),
                "type" => "Unknown argument `type`: send the labels of a piece as `part`.".into(),
                _ => format!("Unknown argument `{key}`: your answer's fields go inside `result`, e.g. {{\"result\": {{\"{key}\": …}}}}."),
            });
        }
        let result = object.get("result").filter(|value| !value.is_null());
        let part = object.get("part").filter(|value| !value.is_null());
        if !loose_ends(args)?.is_empty() && part.is_some() {
            return Err("Send `open` with the `yield` that ends your assignment, not with a `part`.".into());
        }
        if let Some(failed) = object.get("failed").filter(|value| !value.is_null()) {
            if result.is_some() || part.is_some() {
                return Err("Send `failed` on its own: it reports the assignment as not done.".into());
            }
            let why = failed.as_str().map(str::trim).filter(|why| !why.is_empty()).ok_or("`failed` must say why, as text.")?;
            return Ok((Yielded::Error(why.to_owned()), "Reported as failed.".into()));
        }
        if let Some(why) = nothing(args) {
            if result.is_some() || part.is_some() {
                return Err("Send `nothing` on its own: it says there was no work to do.".into());
            }
            return Ok((Yielded::Nothing(why.to_owned()), "Reported as nothing to do.".into()));
        }
        if let Some(why) = said(args, "declined") {
            if result.is_some() || part.is_some() {
                return Err("Send `declined` on its own: it says you won't do the assignment.".into());
            }
            return Ok((Yielded::Declined(why.to_owned()), "Reported as declined.".into()));
        }
        if let Some(part) = part {
            let labels = labels(part).ok_or("`part` must be a label or a list of labels, e.g. [\"findings\"].")?;
            let accepted = format!(
                "Handed in part {}. Keep working; yield again to finish.",
                labels.iter().map(|label| format!("`{label}`")).collect::<Vec<_>>().join(", ")
            );
            return Ok((Yielded::Section { labels, data: result.cloned() }, accepted));
        }
        let Some(result) = result else {
            return match self.schema {
                Some(_) => Err("This assignment needs a `result` matching the schema of this tool's `result` parameter. \
                     Send {\"result\": …}, or {\"failed\": \"why\"} if it can't be done."
                    .into()),
                None => Ok((Yielded::LastTurn, "Done: your last message is your answer.".into())),
            };
        };
        let Some(schema) = &self.schema else {
            return Ok((Yielded::Data(result.clone()), "Result handed in.".into()));
        };
        let problems = check(schema, result);
        if problems.is_empty() {
            return Ok((Yielded::Data(result.clone()), "Result handed in.".into()));
        }
        // JSON sent inside a string, when the schema wants the JSON itself.
        if let Some(parsed) = result.as_str().and_then(|text| serde_json::from_str::<Json>(text).ok())
            && !parsed.is_string()
            && check(schema, &parsed).is_empty()
        {
            return Ok((Yielded::Data(parsed), "Result handed in.".into()));
        }
        let mut message = String::from("The result doesn't match the schema:");
        for problem in problems.iter().take(MAX_PROBLEMS) {
            message.push_str("\n- ");
            message.push_str(problem);
        }
        if problems.len() > MAX_PROBLEMS {
            message.push_str(&format!("\n- …and {} more", problems.len() - MAX_PROBLEMS));
        }
        message.push_str("\nFix these and call yield again with the whole result.");
        Err(message)
    }
}

impl Tool for YieldTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: NAME.into(), description: DESCRIPTION.into(), parameters: self.parameters(), strict: false }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    /// A call only records what was handed in, and the loop keeps the
    /// first one that ends the agent, so calls need no order.
    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Shared
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        match self.take(&args) {
            Ok((yielded, accepted)) => ToolOutput {
                content: vec![util::text(accepted)],
                is_error: false,
                details: ToolDetails { yielded: Some(yielded), ..ToolDetails::default() },
            },
            Err(message) => util::err(message),
        }
    }
}

/// `"a"` or `["a", "b"]`, each label trimmed and none empty.
fn labels(part: &Json) -> Option<Vec<String>> {
    let raw: Vec<&Json> = match part {
        Json::Array(items) => items.iter().collect(),
        single => vec![single],
    };
    let labels: Option<Vec<String>> =
        raw.into_iter().map(|label| label.as_str().map(str::trim).filter(|label| !label.is_empty()).map(str::to_owned)).collect();
    labels.filter(|labels| !labels.is_empty())
}

/// What is wrong with `value` against `schema`, each problem with its path
/// from `result`. Covers what output schemas use: `type` (a name or a list,
/// `integer`, `null`; `nullable: true`), `properties`, `required`,
/// `additionalProperties`, `items`, `enum`, `const`, `minItems`/`maxItems`
/// and `anyOf`/`oneOf` (any branch matching). Other keywords are ignored.
fn check(schema: &Json, value: &Json) -> Vec<String> {
    let mut problems = Vec::new();
    check_at(schema, value, "result", &mut problems);
    problems
}

fn check_at(schema: &Json, value: &Json, path: &str, problems: &mut Vec<String>) {
    let Some(schema) = schema.as_object() else {
        if *schema == Json::Bool(false) {
            problems.push(format!("{path}: not allowed"));
        }
        return;
    };
    let branches = schema.get("anyOf").or_else(|| schema.get("oneOf")).and_then(Json::as_array);
    if let Some(branches) = branches
        && !branches.iter().any(|branch| {
            let mut found = Vec::new();
            check_at(branch, value, path, &mut found);
            found.is_empty()
        })
    {
        problems.push(format!("{path}: matches none of the allowed shapes, got {}", shown(value)));
        return;
    }
    if let Some(expected) = schema.get("const")
        && value != expected
    {
        problems.push(format!("{path}: expected {}, got {}", shown(expected), shown(value)));
        return;
    }
    if let Some(options) = schema.get("enum").and_then(Json::as_array)
        && !options.contains(value)
    {
        let options: Vec<String> = options.iter().map(shown).collect();
        problems.push(format!("{path}: expected one of {}, got {}", options.join(", "), shown(value)));
        return;
    }
    let mut types: Vec<&str> = match schema.get("type") {
        Some(Json::String(name)) => vec![name.as_str()],
        Some(Json::Array(names)) => names.iter().filter_map(Json::as_str).collect(),
        _ => Vec::new(),
    };
    if !types.is_empty() && schema.get("nullable") == Some(&Json::Bool(true)) {
        types.push("null");
    }
    if !types.is_empty() && !types.iter().any(|name| has_type(value, name)) {
        let expected: Vec<&str> = types.iter().map(|name| type_phrase(name)).collect();
        problems.push(format!("{path}: expected {}, got {}", expected.join(" or "), shown(value)));
        return;
    }
    match value {
        Json::Object(object) => {
            let properties = schema.get("properties").and_then(Json::as_object);
            for name in schema.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
                if !object.contains_key(name) {
                    problems.push(format!("{path}.{name}: missing (required)"));
                }
            }
            for (key, item) in object {
                let at = format!("{path}.{key}");
                match properties.and_then(|properties| properties.get(key)) {
                    Some(sub) => check_at(sub, item, &at, problems),
                    None => match schema.get("additionalProperties") {
                        Some(Json::Bool(false)) => {
                            let mut allowed: Vec<&str> = properties.into_iter().flat_map(|p| p.keys()).map(String::as_str).collect();
                            allowed.sort_unstable();
                            problems.push(match allowed.is_empty() {
                                true => format!("{at}: not allowed"),
                                false => format!("{at}: not allowed (fields: {})", allowed.join(", ")),
                            });
                        }
                        Some(sub @ Json::Object(_)) => check_at(sub, item, &at, problems),
                        _ => {}
                    },
                }
            }
        }
        Json::Array(items) => {
            let count = |key: &str| schema.get(key).and_then(Json::as_u64);
            if let Some(min) = count("minItems")
                && (items.len() as u64) < min
            {
                problems.push(format!("{path}: expected at least {min} {}, got {}", plural(min), items.len()));
            }
            if let Some(max) = count("maxItems")
                && (items.len() as u64) > max
            {
                problems.push(format!("{path}: expected at most {max} {}, got {}", plural(max), items.len()));
            }
            if let Some(sub) = schema.get("items").filter(|sub| sub.is_object() || sub.is_boolean()) {
                for (index, item) in items.iter().enumerate() {
                    check_at(sub, item, &format!("{path}[{index}]"), problems);
                }
            }
        }
        _ => {}
    }
}

fn plural(count: u64) -> &'static str {
    if count == 1 { "item" } else { "items" }
}

/// Whether `value` is of JSON-schema type `name`; an unknown name passes.
fn has_type(value: &Json, name: &str) -> bool {
    match name {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn type_phrase(name: &str) -> &str {
    match name {
        "string" => "a string",
        "number" => "a number",
        "integer" => "an integer",
        "boolean" => "true or false",
        "object" => "an object",
        "array" => "an array",
        "null" => "null",
        other => other,
    }
}

/// A value as a problem quotes it: scalars as JSON (long strings cut),
/// objects and arrays by kind.
fn shown(value: &Json) -> String {
    match value {
        Json::String(text) if text.chars().count() > SHOWN_CHARS => {
            let cut: String = text.chars().take(SHOWN_CHARS).collect();
            format!("{}…\"", Json::String(cut).to_string().trim_end_matches('"'))
        }
        Json::Object(_) => "an object".into(),
        Json::Array(_) => "an array".into(),
        scalar => scalar.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::tools::testing::Harness;

    fn schema() -> Json {
        json!({
            "type": "object",
            "properties": {
                "summary": { "type": "string" },
                "verdict": { "enum": ["pass", "fail"] },
                "files": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": { "path": { "type": "string" }, "line": { "type": ["integer", "null"] } },
                        "required": ["path"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["summary", "files"],
            "additionalProperties": false,
        })
    }

    /// What the call handed in (`None`: refused) and its text.
    fn call(tool: &YieldTool, args: Json) -> (Option<Yielded>, String) {
        let h = Harness::new();
        let output = h.run(tool, args);
        assert_eq!(output.is_error, output.details.yielded.is_none());
        let text = h.text(&output);
        (output.details.yielded, text)
    }

    #[test]
    fn a_result_is_handed_in_and_checked_against_the_schema() {
        let free = YieldTool::new(None);
        assert_eq!(call(&free, json!({ "result": "found it" })).0, Some(Yielded::Data(json!("found it"))));
        let tool = YieldTool::new(Some(schema()));
        let good =
            json!({ "summary": "ok", "verdict": "pass", "files": [{ "path": "a.rs", "line": 3 }, { "path": "b.rs", "line": null }] });
        let (yielded, text) = call(&tool, json!({ "result": good }));
        assert_eq!(yielded, Some(Yielded::Data(good.clone())), "{text}");
        // The same JSON sent inside a string is taken as the JSON.
        let (yielded, text) = call(&tool, json!({ "result": good.to_string() }));
        assert_eq!(yielded, Some(Yielded::Data(good)), "{text}");
    }

    #[test]
    fn schema_problems_name_their_paths() {
        let tool = YieldTool::new(Some(schema()));
        let bad = json!({
            "verdict": "maybe",
            "files": [{ "path": "a.rs" }, { "path": "b.rs", "line": 1.5 }, { "path": 42 }, { "line": 2 }],
        });
        let (yielded, text) = call(&tool, json!({ "result": bad }));
        assert_eq!(yielded, None);
        for problem in [
            "- result.summary: missing (required)",
            "- result.verdict: expected one of \"pass\", \"fail\", got \"maybe\"",
            "- result.files[1].line: expected an integer or null, got 1.5",
            "- result.files[2].path: expected a string, got 42",
            "- result.files[3].path: missing (required)",
        ] {
            assert!(text.contains(problem), "{problem} in {text}");
        }
        assert!(!text.contains("more") && text.ends_with("\nFix these and call yield again with the whole result."), "{text}");
        // Five listed, the rest counted.
        let many: Vec<Json> = (0..7).map(|_| json!({ "path": 42 })).collect();
        let (_, text) = call(&tool, json!({ "result": { "summary": "s", "files": many } }));
        assert!(text.contains("- result.files[4].path: expected a string, got 42\n- …and 2 more\n"), "{text}");
        assert!(!text.contains("files[5]"), "{text}");
        let (_, text) = call(&tool, json!({ "result": { "summary": "s", "files": [], "extra": true } }));
        assert!(text.contains("result.files: expected at least 1 item, got 0"), "{text}");
        assert!(text.contains("result.extra: not allowed (fields: files, summary, verdict)"), "{text}");
        let (_, text) = call(&tool, json!({ "result": ["not", "an", "object"] }));
        assert!(text.contains("- result: expected an object, got an array"), "{text}");
        let constant = YieldTool::new(Some(json!({ "type": "object", "properties": { "kind": { "const": "report" } } })));
        let (_, text) = call(&constant, json!({ "result": { "kind": "memo" } }));
        assert!(text.contains("result.kind: expected \"report\", got \"memo\""), "{text}");
    }

    #[test]
    fn failed_reports_an_error() {
        let tool = YieldTool::new(Some(schema()));
        let (yielded, _) = call(&tool, json!({ "failed": "The API key is missing." }));
        assert_eq!(yielded, Some(Yielded::Error("The API key is missing.".into())));
        let (yielded, text) = call(&tool, json!({ "failed": "x", "result": { "summary": "s" } }));
        assert!(yielded.is_none() && text.contains("on its own"), "{text}");
        let (yielded, _) = call(&tool, json!({ "failed": "  " }));
        assert_eq!(yielded, None);
    }

    #[test]
    fn nothing_says_there_was_no_work_whatever_the_schema() {
        let tool = YieldTool::new(Some(schema()));
        let args = json!({ "nothing": " The diff is empty. " });
        assert_eq!(handed_in(&args), "Nothing to do: The diff is empty.");
        assert_eq!(call(&tool, args).0, Some(Yielded::Nothing("The diff is empty.".into())));
        let (yielded, text) = call(&tool, json!({ "nothing": "x", "result": { "summary": "s" } }));
        assert!(yielded.is_none() && text.contains("`nothing` on its own"), "{text}");
        // Left blank beside a result, it says nothing.
        assert_eq!(call(&YieldTool::new(None), json!({ "nothing": "", "result": "r" })).0, Some(Yielded::Data(json!("r"))));
    }

    #[test]
    fn declined_says_why_whatever_the_schema() {
        let tool = YieldTool::new(Some(schema()));
        let args = json!({ "declined": " It asks for someone's password. " });
        assert_eq!(handed_in(&args), "Declined: It asks for someone's password.");
        assert_eq!(call(&tool, args).0, Some(Yielded::Declined("It asks for someone's password.".into())));
        let (yielded, text) = call(&tool, json!({ "declined": "x", "result": { "summary": "s" } }));
        assert!(yielded.is_none() && text.contains("`declined` on its own"), "{text}");
    }

    #[test]
    fn loose_ends_go_beside_the_result() {
        let tool = YieldTool::new(None);
        let args = json!({ "result": "r", "open": ["a.rs: not tested", " "] });
        assert_eq!(loose_ends(&args).unwrap(), ["a.rs: not tested"]);
        assert_eq!(call(&tool, args).0, Some(Yielded::Data(json!("r"))));
        assert_eq!(loose_ends(&json!({ "failed": "x", "open": "one" })).unwrap(), ["one"]);
        let (yielded, text) = call(&tool, json!({ "result": "r", "open": [{ "title": "x" }] }));
        assert!(yielded.is_none() && text.contains("`open` must be a list of texts"), "{text}");
        let (yielded, text) = call(&tool, json!({ "part": "p", "result": "r", "open": ["x"] }));
        assert!(yielded.is_none() && text.contains("not with a `part`"), "{text}");
    }

    #[test]
    fn part_hands_in_a_section() {
        let tool = YieldTool::new(Some(schema()));
        let (yielded, text) = call(&tool, json!({ "part": "findings" }));
        assert_eq!(yielded, Some(Yielded::Section { labels: vec!["findings".into()], data: None }));
        assert!(text.contains("`findings`") && text.contains("Keep working"), "{text}");
        let (yielded, _) = call(&tool, json!({ "part": ["api", "ui"], "result": "both looked at" }));
        assert_eq!(yielded, Some(Yielded::Section { labels: vec!["api".into(), "ui".into()], data: Some(json!("both looked at")) }));
        let (yielded, _) = call(&tool, json!({ "part": [] }));
        assert_eq!(yielded, None);
    }

    #[test]
    fn nothing_sent_ends_on_the_last_turn_unless_a_schema_wants_a_result() {
        assert_eq!(call(&YieldTool::new(None), json!({})).0, Some(Yielded::LastTurn));
        let (yielded, text) = call(&YieldTool::new(Some(schema())), json!({}));
        assert_eq!(yielded, None);
        assert!(text.contains("needs a `result`") && text.contains("{\"failed\": \"why\"}"), "{text}");
        let (yielded, text) = call(&YieldTool::new(None), json!({ "data": "old style" }));
        assert!(yielded.is_none() && text.contains("send your answer as `result`"), "{text}");
        let (_, text) = call(&YieldTool::new(Some(schema())), json!({ "summary": "s" }));
        assert!(text.contains("go inside `result`"), "{text}");
    }

    #[test]
    fn the_schema_is_the_result_parameter() {
        let spec = YieldTool::new(Some(schema())).spec();
        assert_eq!(spec.name, "yield");
        let result = &spec.parameters["properties"]["result"];
        assert_eq!(result["properties"], schema()["properties"]);
        assert_eq!(result["required"], json!(["summary", "files"]));
        let free = YieldTool::new(None).spec();
        assert_eq!(free.parameters["properties"]["result"]["description"], "Your answer: text or JSON.");
        assert_eq!(YieldTool::new(None).concurrency(&json!({})), Concurrency::Shared);
    }
}
