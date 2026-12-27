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
        Self { schema: schema.map(normalize_schema) }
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

/// Normalize a JTD (RFC 8927) output schema—or a mixed schema containing JTD
/// forms—into standard JSON Schema so both provider tool definitions
/// ([`YieldTool::parameters`]) and runtime validation ([`check_at`]) enforce
/// it. Already-standard JSON Schema passes through unchanged (idempotent).
pub(crate) fn normalize_schema(schema: Json) -> Json {
    let defs = schema.as_object().and_then(|obj| obj.get("definitions")).and_then(Json::as_object).cloned();
    let mut resolving = Vec::new();
    normalize_node(schema, defs.as_ref(), &mut resolving, true)
}

fn normalize_node(schema: Json, defs: Option<&serde_json::Map<String, Json>>, resolving: &mut Vec<String>, is_root: bool) -> Json {
    let Json::Object(mut obj) = schema else { return schema };

    // JTD `ref` form: inline local definition when present and non-cyclic.
    if let Some(target) = obj.get("ref").and_then(Json::as_str).map(str::to_owned)
        && !obj.contains_key("$ref")
        && let Some(def) = defs.and_then(|d| d.get(&target)).cloned()
        && !resolving.contains(&target)
    {
        let meta_desc = extract_metadata_description(&mut obj);
        let top_desc = obj.get("description").and_then(Json::as_str).map(str::to_owned).or(meta_desc);
        let nullable = obj.get("nullable") == Some(&Json::Bool(true));
        resolving.push(target);
        let mut resolved = normalize_node(def, defs, resolving, false);
        resolving.pop();
        if let Some(map) = resolved.as_object_mut() {
            if let Some(desc) = top_desc {
                map.entry("description".to_owned()).or_insert(Json::String(desc));
            }
            if nullable {
                map.insert("nullable".to_owned(), Json::Bool(true));
            }
        }
        return resolved;
    }

    // Hoist JTD `metadata.description` -> `description` and drop JTD `metadata`.
    if let Some(desc) = extract_metadata_description(&mut obj) {
        obj.entry("description".to_owned()).or_insert(Json::String(desc));
    }

    // Drop root JTD `definitions` once JTD `ref`s are resolved, preserving JSON Schema `$ref` definitions.
    if is_root && obj.contains_key("definitions") && !contains_json_schema_ref(&obj) {
        obj.remove("definitions");
    }

    // JTD `discriminator` + `mapping` form -> JSON Schema `oneOf`.
    if let Some(tag) = obj.get("discriminator").and_then(Json::as_str).map(str::to_owned)
        && let Some(Json::Object(mapping)) = obj.remove("mapping")
    {
        obj.remove("discriminator");
        let mut entries: Vec<(String, Json)> = mapping.into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let branches: Vec<Json> = entries
            .into_iter()
            .map(|(variant_name, variant_schema)| {
                let mut branch = normalize_node(variant_schema, defs, resolving, false);
                if let Some(map) = branch.as_object_mut() {
                    map.entry("type".to_owned()).or_insert_with(|| Json::String("object".into()));
                    let props = map.entry("properties".to_owned()).or_insert_with(|| Json::Object(serde_json::Map::new()));
                    if let Some(props_map) = props.as_object_mut() {
                        props_map.insert(tag.clone(), json!({ "const": variant_name }));
                    }
                    let req = map.entry("required".to_owned()).or_insert_with(|| Json::Array(Vec::new()));
                    if let Some(req_arr) = req.as_array_mut()
                        && !req_arr.iter().any(|v| v.as_str() == Some(tag.as_str()))
                    {
                        req_arr.push(Json::String(tag.clone()));
                        req_arr.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                    }
                }
                branch
            })
            .collect();
        obj.insert("oneOf".to_owned(), Json::Array(branches));
        return Json::Object(obj);
    }

    // JTD `elements` form -> JSON Schema array (`type: "array"`, `items: ...`).
    if let Some(elements) = obj.remove("elements") {
        obj.entry("type".to_owned()).or_insert_with(|| Json::String("array".into()));
        obj.entry("items".to_owned()).or_insert(elements);
    }

    // JTD `values` form -> JSON Schema map (`type: "object"`, `additionalProperties: ...`).
    if let Some(values) = obj.remove("values") {
        obj.entry("type".to_owned()).or_insert_with(|| Json::String("object".into()));
        obj.entry("additionalProperties".to_owned()).or_insert(values);
    }

    // JTD `type` primitives (RFC 8927 §2.2.2) -> JSON Schema types.
    if let Some(Json::String(ty)) = obj.get("type").cloned()
        && let Some((mapped, format)) = jtd_type(&ty)
    {
        obj.insert("type".to_owned(), Json::String(mapped.into()));
        if let Some(fmt) = format {
            obj.entry("format".to_owned()).or_insert_with(|| Json::String(fmt.into()));
        }
    }

    // JTD `properties` / `optionalProperties` form.
    // In JTD, `properties` and `optionalProperties` never appear with `required`,
    // and every key under `properties` is required.
    let has_type = obj.contains_key("type");
    let has_required = obj.contains_key("required");
    let has_props = obj.get("properties").is_some_and(Json::is_object);
    let has_opt_props = obj.get("optionalProperties").is_some_and(Json::is_object);
    let is_jtd_properties = !has_required && ((has_props && !has_type) || has_opt_props);

    if has_props || has_opt_props {
        let mut required_keys: Vec<String> = Vec::new();
        let mut merged = serde_json::Map::new();
        if let Some(Json::Object(props)) = obj.remove("properties") {
            for (k, v) in props {
                if is_jtd_properties {
                    required_keys.push(k.clone());
                }
                merged.insert(k, normalize_node(v, defs, resolving, false));
            }
        }
        if let Some(Json::Object(opt_props)) = obj.remove("optionalProperties") {
            for (k, v) in opt_props {
                merged.entry(k).or_insert_with(|| normalize_node(v, defs, resolving, false));
            }
        }
        obj.insert("properties".to_owned(), Json::Object(merged));
        if is_jtd_properties {
            obj.entry("type".to_owned()).or_insert_with(|| Json::String("object".into()));
            if !required_keys.is_empty() {
                required_keys.sort();
                obj.insert("required".to_owned(), Json::Array(required_keys.into_iter().map(Json::String).collect()));
            }
        }
    }

    // Infer missing `type` for partial object/array schemas when unambiguous.
    if !obj.contains_key("type")
        && !obj.contains_key("anyOf")
        && !obj.contains_key("oneOf")
        && !obj.contains_key("allOf")
        && !obj.contains_key("enum")
        && !obj.contains_key("const")
    {
        if obj.contains_key("properties") || obj.contains_key("required") || obj.contains_key("additionalProperties") {
            obj.insert("type".to_owned(), Json::String("object".into()));
        } else if obj.contains_key("items") || obj.contains_key("minItems") || obj.contains_key("maxItems") {
            obj.insert("type".to_owned(), Json::String("array".into()));
        }
    }

    // Recurse into nested JSON Schema subschemas.
    if let Some(items) = obj.remove("items") {
        let items = match items {
            Json::Array(arr) => Json::Array(arr.into_iter().map(|s| normalize_node(s, defs, resolving, false)).collect()),
            other => normalize_node(other, defs, resolving, false),
        };
        obj.insert("items".to_owned(), items);
    }
    if let Some(addl) = obj.remove("additionalProperties") {
        let addl = match addl {
            Json::Object(_) => normalize_node(addl, defs, resolving, false),
            other => other,
        };
        obj.insert("additionalProperties".to_owned(), addl);
    }
    for combiner in ["anyOf", "oneOf", "allOf"] {
        if let Some(Json::Array(branches)) = obj.remove(combiner) {
            let normalized = branches.into_iter().map(|b| normalize_node(b, defs, resolving, false)).collect();
            obj.insert(combiner.to_owned(), Json::Array(normalized));
        }
    }

    Json::Object(obj)
}

fn extract_metadata_description(obj: &mut serde_json::Map<String, Json>) -> Option<String> {
    let meta = obj.remove("metadata")?;
    meta.as_object().and_then(|m| m.get("description")).and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn jtd_type(name: &str) -> Option<(&'static str, Option<&'static str>)> {
    match name {
        "int8" | "uint8" | "int16" | "uint16" | "int32" | "uint32" => Some(("integer", None)),
        "float32" | "float64" => Some(("number", None)),
        "timestamp" => Some(("string", Some("date-time"))),
        _ => None,
    }
}

fn contains_json_schema_ref(map: &serde_json::Map<String, Json>) -> bool {
    if map.contains_key("$ref") {
        return true;
    }
    map.values().any(value_contains_json_schema_ref)
}

fn value_contains_json_schema_ref(value: &Json) -> bool {
    match value {
        Json::Object(map) => contains_json_schema_ref(map),
        Json::Array(items) => items.iter().any(value_contains_json_schema_ref),
        _ => false,
    }
}

/// What is wrong with `value` against `schema`, each problem with its path
/// from `result`. Covers what output schemas use: `type` (a name or a list,
/// `integer`, `null`; `nullable: true`), `properties`, `required`,
/// `additionalProperties`, `items`, `enum`, `const`, `minItems`/`maxItems`,
/// `allOf`, and `anyOf`/`oneOf` (any branch matching). Other keywords are ignored.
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
    if value.is_null() && schema.get("nullable") == Some(&Json::Bool(true)) {
        return;
    }
    if let Some(branches) = schema.get("allOf").and_then(Json::as_array) {
        for branch in branches {
            check_at(branch, value, path, problems);
        }
    }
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

    #[test]
    fn bundled_runner_and_reviewer_schemas_reject_invalid_and_accept_valid_payloads() {
        let runner_def = crate::subagent::defs::parse_agent(crate::subagent::bundled_definition("runner").unwrap()).unwrap();
        let runner_tool = YieldTool::new(runner_def.output.clone());
        let runner_param = &runner_tool.spec().parameters["properties"]["result"];
        assert_eq!(runner_param["type"], "object");
        assert_eq!(runner_param["required"], json!(["summary", "files"]));
        assert!(runner_param.get("optionalProperties").is_none());
        assert!(runner_param["properties"]["files"].get("elements").is_none());
        assert_eq!(runner_param["properties"]["files"]["type"], "array");
        assert_eq!(runner_param["properties"]["files"]["items"]["required"], json!(["path", "note"]));

        // Runner rejects empty object, plain string, missing required fields, and bad types.
        let (y, text) = call(&runner_tool, json!({ "result": {} }));
        assert_eq!(y, None);
        assert!(text.contains("result.summary: missing (required)") && text.contains("result.files: missing (required)"), "{text}");
        let (y, text) = call(&runner_tool, json!({ "result": "Done." }));
        assert_eq!(y, None);
        assert!(text.contains("result: expected an object, got \"Done.\""), "{text}");
        let (y, text) = call(&runner_tool, json!({ "result": { "summary": "ok", "files": [{ "path": "app.py" }] } }));
        assert_eq!(y, None);
        assert!(text.contains("result.files[0].note: missing (required)"), "{text}");
        let (y, text) = call(&runner_tool, json!({ "result": { "summary": "ok", "files": [], "details": 42 } }));
        assert_eq!(y, None);
        assert!(text.contains("result.details: expected a string, got 42"), "{text}");

        // Runner accepts valid objects with or without optional `details`.
        let valid_runner = json!({ "summary": "Found it.", "files": [{ "path": "app.py:1-10", "note": "entry point" }] });
        assert_eq!(call(&runner_tool, json!({ "result": valid_runner })).0, Some(Yielded::Data(valid_runner)));
        let with_details = json!({ "summary": "Found it.", "files": [], "details": "Full walkthrough." });
        assert_eq!(call(&runner_tool, json!({ "result": with_details })).0, Some(Yielded::Data(with_details)));

        let reviewer_def = crate::subagent::defs::parse_agent(crate::subagent::bundled_definition("reviewer").unwrap()).unwrap();
        let reviewer_tool = YieldTool::new(reviewer_def.output.clone());
        let reviewer_param = &reviewer_tool.spec().parameters["properties"]["result"];
        assert_eq!(reviewer_param["type"], "object");
        assert_eq!(reviewer_param["required"], json!(["verdict", "summary", "issues"]));
        assert!(reviewer_param["properties"]["issues"].get("elements").is_none());
        assert_eq!(reviewer_param["properties"]["issues"]["type"], "array");
        assert_eq!(reviewer_param["properties"]["issues"]["items"]["required"], json!(["path", "severity", "problem", "fix"]));

        // Reviewer rejects malformed issues, missing required fields, plain string, and bad enums.
        let (y, text) = call(&reviewer_tool, json!({ "result": { "issues": [12345] } }));
        assert_eq!(y, None);
        assert!(
            text.contains("result.verdict: missing (required)")
                && text.contains("result.summary: missing (required)")
                && text.contains("result.issues[0]: expected an object, got 12345"),
            "{text}"
        );
        let (y, text) = call(&reviewer_tool, json!({ "result": { "verdict": "approve", "blockers": [] } }));
        assert_eq!(y, None);
        assert!(text.contains("result.summary: missing (required)") && text.contains("result.issues: missing (required)"), "{text}");
        let (y, text) = call(&reviewer_tool, json!({ "result": "Done." }));
        assert_eq!(y, None);
        assert!(text.contains("result: expected an object, got \"Done.\""), "{text}");
        let (y, text) = call(&reviewer_tool, json!({ "result": {} }));
        assert_eq!(y, None);
        assert!(text.contains("result.verdict: missing (required)"), "{text}");
        let (y, text) = call(
            &reviewer_tool,
            json!({ "result": { "verdict": "changes", "summary": "bug", "issues": [{ "path": "a.rs:1", "severity": "critical", "problem": "bad", "fix": "fix" }] } }),
        );
        assert_eq!(y, None);
        assert!(text.contains("result.issues[0].severity: expected one of \"blocker\", \"major\", \"minor\", got \"critical\""), "{text}");

        // Reviewer accepts valid approve and changes payloads.
        let approve = json!({ "verdict": "approve", "summary": "Looks good.", "issues": [] });
        assert_eq!(call(&reviewer_tool, json!({ "result": approve })).0, Some(Yielded::Data(approve)));
        let changes = json!({
            "verdict": "changes",
            "summary": "One blocker.",
            "issues": [{ "path": "src/lib.rs:40", "severity": "blocker", "problem": "leaks", "fix": "close handle" }]
        });
        assert_eq!(call(&reviewer_tool, json!({ "result": changes })).0, Some(Yielded::Data(changes)));
    }

    #[test]
    fn custom_jtd_schemas_normalize_for_parameters_and_validation() {
        let jtd = json!({
            "definitions": {
                "tag": {
                    "properties": {
                        "name": { "type": "string", "metadata": { "description": "Tag name" } },
                        "weight": { "type": "uint16" }
                    }
                }
            },
            "metadata": { "description": "Custom JTD report" },
            "properties": {
                "status": { "enum": ["ok", "warn", "fail"], "metadata": { "description": "Overall status" } },
                "score": { "type": "float64" },
                "count": { "type": "int32" },
                "checkedAt": { "type": "timestamp" },
                "tags": { "elements": { "ref": "tag" } },
                "metrics": { "values": { "type": "float32" } }
            },
            "optionalProperties": {
                "note": { "type": "string", "nullable": true, "metadata": { "description": "Optional note" } },
                "outcome": {
                    "discriminator": "kind",
                    "mapping": {
                        "pass": { "properties": { "elapsedMs": { "type": "uint32" } } },
                        "skip": { "properties": { "reason": { "type": "string" } } }
                    }
                }
            }
        });

        let tool = YieldTool::new(Some(jtd.clone()));
        let param = &tool.spec().parameters["properties"]["result"];
        assert_eq!(param["type"], "object");
        assert_eq!(param["description"], "Custom JTD report");
        assert!(param.get("metadata").is_none());
        assert!(param.get("optionalProperties").is_none());
        assert!(param.get("definitions").is_none());
        assert_eq!(param["required"], json!(["checkedAt", "count", "metrics", "score", "status", "tags"]));
        assert_eq!(param["properties"]["status"]["description"], "Overall status");
        assert_eq!(param["properties"]["score"]["type"], "number");
        assert_eq!(param["properties"]["count"]["type"], "integer");
        assert_eq!(param["properties"]["checkedAt"]["type"], "string");
        assert_eq!(param["properties"]["checkedAt"]["format"], "date-time");
        assert_eq!(param["properties"]["tags"]["type"], "array");
        assert_eq!(param["properties"]["tags"]["items"]["type"], "object");
        assert_eq!(param["properties"]["tags"]["items"]["required"], json!(["name", "weight"]));
        assert_eq!(param["properties"]["tags"]["items"]["properties"]["weight"]["type"], "integer");
        assert_eq!(param["properties"]["metrics"]["type"], "object");
        assert_eq!(param["properties"]["metrics"]["additionalProperties"]["type"], "number");
        assert_eq!(param["properties"]["note"]["description"], "Optional note");
        assert!(param["properties"]["outcome"]["oneOf"].is_array());

        // Idempotent on already-normalized JSON Schema.
        assert_eq!(normalize_schema(param.clone()), *param);

        // Enforces required fields, primitive types, nested elements, values map, enum, nullable, and discriminator.
        let (y, text) = call(&tool, json!({ "result": {} }));
        assert_eq!(y, None);
        assert!(text.contains("result.status: missing (required)") && text.contains("…and 1 more"), "{text}");
        let (y, text) = call(
            &tool,
            json!({ "result": { "checkedAt": "2026-12-27T08:00:00Z", "count": 1, "metrics": {}, "score": 1.0, "status": "ok" } }),
        );
        assert_eq!(y, None);
        assert!(text.contains("result.tags: missing (required)"), "{text}");

        let (y, text) = call(&tool, json!({ "result": "Done." }));
        assert_eq!(y, None);
        assert!(text.contains("result: expected an object"), "{text}");

        let (y, text) = call(
            &tool,
            json!({
                "result": {
                    "status": "bad",
                    "score": "high",
                    "count": 1.5,
                    "checkedAt": 99,
                    "tags": [{ "name": "perf" }],
                    "metrics": { "cpu": "fast" }
                }
            }),
        );
        assert_eq!(y, None);
        assert!(text.contains("result.status: expected one of \"ok\", \"warn\", \"fail\""), "{text}");
        assert!(text.contains("result.score: expected a number"), "{text}");
        assert!(text.contains("result.count: expected an integer"), "{text}");
        assert!(text.contains("result.checkedAt: expected a string"), "{text}");

        let (y, text) = call(
            &tool,
            json!({
                "result": {
                    "status": "ok",
                    "score": 9.5,
                    "count": 3,
                    "checkedAt": "2026-12-27T08:00:00Z",
                    "tags": [{ "name": "perf" }],
                    "metrics": { "cpu": "fast" },
                    "outcome": { "kind": "pass" }
                }
            }),
        );
        assert_eq!(y, None);
        assert!(text.contains("result.tags[0].weight: missing (required)"), "{text}");
        assert!(text.contains("result.metrics.cpu: expected a number"), "{text}");
        assert!(text.contains("result.outcome: matches none of the allowed shapes"), "{text}");

        let valid = json!({
            "status": "ok",
            "score": 9.5,
            "count": 3,
            "checkedAt": "2026-12-27T08:00:00Z",
            "tags": [{ "name": "perf", "weight": 10 }],
            "metrics": { "cpu": 0.42 },
            "note": null,
            "outcome": { "kind": "pass", "elapsedMs": 120 }
        });
        assert_eq!(call(&tool, json!({ "result": valid })).0, Some(Yielded::Data(valid)));

        // Nullable enum accepts null cleanly.
        let nullable_enum = YieldTool::new(Some(json!({
            "properties": { "choice": { "enum": ["a", "b"], "nullable": true } }
        })));
        assert_eq!(call(&nullable_enum, json!({ "result": { "choice": null } })).0, Some(Yielded::Data(json!({ "choice": null }))));
        assert_eq!(call(&nullable_enum, json!({ "result": { "choice": "c" } })).0, None);
    }
}
