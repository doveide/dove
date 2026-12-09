//! What MCP adds to a request, frozen once per session so the prompt prefix
//! (system prompt and tool list) stays byte-identical across turns and
//! between the lead and its workers.
//!
//! Small setups send every MCP tool directly. When the tools' schemas would
//! cost more than the direct budget (a share of the model's context
//! window), the session is *deferred*: no `mcp__*` tool is sent; the system
//! prompt carries a compact routing table (one line per tool) and three
//! small gateway tools reach the rest: [`McpSearch`], [`McpDescribe`] and
//! [`McpCall`]. The gateway tools are always present when MCP is
//! configured, so a server that connects after the freeze is usable too: it
//! is announced with a note in the conversation instead of a change to the
//! prefix.

use std::{collections::HashSet, fmt::Write as _, sync::Arc};

use dove_agent_model::{McpCard, McpHit, ToolCard};
use dove_llm::{Json, ToolSpec};
use serde_json::json;

use super::{McpHub, tool::McpTool};
use crate::{
    flow::McpAllow,
    tools::{Tier, Tool, ToolCx, ToolOutput, ToolTier, util},
};

/// The direct budget when the model's context window is unknown.
pub(crate) const DIRECT_BUDGET_TOKENS: usize = 6_000;
/// Share of the context window MCP tool schemas may take before deferring,
/// in percent, and the bounds of that budget.
const BUDGET_PERCENT: usize = 3;
const BUDGET_MIN: usize = 2_000;
const BUDGET_MAX: usize = 15_000;
/// Lines of the routing table, all servers together.
const TABLE_LINES: usize = 150;
/// Fewest lines a truncated server keeps.
const SERVER_MIN_LINES: usize = 3;
/// Characters per routing line.
const LINE_CHARS: usize = 100;
/// Characters of one server's `instructions` in the system prompt.
pub(crate) const INSTRUCTIONS_CHARS: usize = 1_500;
/// Results of one `mcp_search`.
const SEARCH_RESULTS: usize = 25;
/// Tools one `mcp_describe` shows at most.
const DESCRIBE_MAX: usize = 10;
/// New tool names a late-tools note lists.
const LATE_NAMES: usize = 12;

/// The routing table's first line.
pub(crate) const ROUTING_HEADING: &str = "## MCP tools behind the gateway";
const ROUTING_GUIDANCE: &str = "These tools are not in your tool list and cannot be called by name. Find one with \
     `mcp_search` (keywords), read its parameters with `mcp_describe`, then run it with `mcp_call`: the listed name goes \
     in `name`, its input in `arguments`.";

/// The session's MCP surface, frozen at the first request.
pub(crate) struct McpSnapshot {
    pub deferred: bool,
    /// Sent in every request that uses MCP: the direct tools (when not
    /// deferred) and the gateway tools.
    pub tools: Vec<Arc<dyn Tool>>,
    /// The routing table, when deferred.
    pub block: Option<String>,
    /// `(server, instructions)`, capped.
    pub instructions: Vec<(String, String)>,
    /// Tool names that existed at the freeze.
    pub known: HashSet<String>,
    /// Every MCP tool at the freeze (a view picks from them) and the
    /// direct-tools budget it was frozen with.
    all: Vec<Arc<McpTool>>,
    budget: usize,
    hub: Arc<McpHub>,
}

/// The direct budget for a model with `context_window` tokens (0: unknown).
pub(crate) fn direct_budget(context_window: u32) -> usize {
    if context_window == 0 {
        return DIRECT_BUDGET_TOKENS;
    }
    (context_window as usize * BUDGET_PERCENT / 100).clamp(BUDGET_MIN, BUDGET_MAX)
}

/// Estimated tokens of a tool as a request carries it: its name,
/// description and serialized schema.
pub(crate) fn spec_tokens(spec: &ToolSpec) -> usize {
    estimate_tokens(&spec.name) + estimate_tokens(&spec.description) + estimate_tokens(&spec.parameters.to_string())
}

/// Tokens `text` likely costs with the byte-pair tokenizers current models
/// use: a letter run costs one token per six letters (common words are
/// single tokens, identifiers split), a digit run one per three digits, a
/// punctuation run one per two characters (JSON's `":"`, `{"` merge), a
/// line break one, spaces nothing (they join the next word), and any other
/// character one. Closer than characters / 4 for schemas, which are mostly
/// short keys and punctuation.
pub(crate) fn estimate_tokens(text: &str) -> usize {
    #[derive(PartialEq, Clone, Copy)]
    enum Run {
        None,
        Letters,
        Digits,
        Punct,
    }
    let cost = |run: Run, len: usize| match run {
        Run::None => 0,
        Run::Letters => len.div_ceil(6),
        Run::Digits => len.div_ceil(3),
        Run::Punct => len.div_ceil(2),
    };
    let mut total = 0;
    let mut run = Run::None;
    let mut len = 0;
    for c in text.chars() {
        let kind = if c.is_ascii_alphabetic() {
            Run::Letters
        } else if c.is_ascii_digit() {
            Run::Digits
        } else if c.is_ascii_punctuation() {
            Run::Punct
        } else {
            Run::None
        };
        if kind != run || kind == Run::None {
            total += cost(run, len);
            run = kind;
            len = 0;
        }
        match kind {
            Run::None if c == '\n' => total += 1,
            Run::None if c.is_whitespace() => {}
            Run::None => total += 1,
            _ => len += 1,
        }
    }
    total + cost(run, len)
}

impl McpSnapshot {
    /// Freeze the hub's surface, deferring above `budget` tokens of tool
    /// schemas ([`direct_budget`]).
    pub fn freeze(hub: &Arc<McpHub>, budget: usize) -> Self {
        Self::build(hub, hub.mcp_tools(), hub.instructions(), budget, None)
    }

    /// What an agent granted `allow` gets of this snapshot: only its
    /// servers' (or tools') direct tools, routing lines and instructions,
    /// and gateway tools that refuse the rest.
    pub fn view(&self, allow: &McpAllow) -> Self {
        let tools: Vec<Arc<McpTool>> = self.all.iter().filter(|tool| allow.allows(&tool.server, &tool.mcp_name)).cloned().collect();
        let instructions: Vec<(String, String)> =
            self.instructions.iter().filter(|(server, _)| allow.allows_server(server)).cloned().collect();
        Self::build(&self.hub, tools, instructions, self.budget, Some(Arc::new(allow.clone())))
    }

    fn build(
        hub: &Arc<McpHub>,
        tools: Vec<Arc<McpTool>>,
        instructions: Vec<(String, String)>,
        budget: usize,
        allow: Option<Arc<McpAllow>>,
    ) -> Self {
        let entries: Vec<(String, ToolSpec)> = tools.iter().map(|tool| (tool.server.clone(), tool.spec())).collect();
        let deferred = entries.iter().map(|(_, spec)| spec_tokens(spec)).sum::<usize>() > budget;
        let known = entries.iter().map(|(_, spec)| spec.name.clone()).collect();
        let block = deferred.then(|| routing_table(&entries));
        let mut sent: Vec<Arc<dyn Tool>> =
            if deferred { Vec::new() } else { tools.iter().map(|tool| tool.clone() as Arc<dyn Tool>).collect() };
        sent.push(Arc::new(McpSearch { hub: hub.clone(), allow: allow.clone() }));
        sent.push(Arc::new(McpDescribe { hub: hub.clone(), allow: allow.clone() }));
        sent.push(Arc::new(McpCall { hub: hub.clone(), allow: allow.clone() }));
        let instructions = instructions.into_iter().map(|(server, text)| (server, clip(text.trim(), INSTRUCTIONS_CHARS))).collect();
        Self { deferred, tools: sent, block, instructions, known, all: tools, budget, hub: hub.clone() }
    }

    /// The note announcing tools of `server` that appeared after the
    /// freeze, if any.
    pub fn late_tools_note(&self, server: &str, hub: &McpHub) -> Option<String> {
        let new: Vec<String> = hub
            .mcp_tools()
            .iter()
            .filter(|tool| tool.server == server && !self.known.contains(&tool.name))
            .map(|tool| tool.name.clone())
            .collect();
        if new.is_empty() {
            return None;
        }
        let names: Vec<String> = new.iter().take(LATE_NAMES).map(|name| format!("`{name}`")).collect();
        let more = new.len().saturating_sub(names.len());
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        Some(format!(
            "<system-reminder>\nMCP server `{server}` connected after this session started, so its tools are not in your \
             tool list. Find them with `mcp_search`, check parameters with `mcp_describe`, and run them with `mcp_call` \
             (the tool's name goes in `name`). New tools: {}{more}.\n</system-reminder>",
            names.join(", ")
        ))
    }
}

/// The first sentence of `text`, on one line.
fn first_sentence(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.find(". ") {
        Some(end) => flat[..=end].to_owned(),
        None => flat,
    }
}

/// `text` cut to `max` characters, with an ellipsis when cut.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// `- name: first sentence`, at most [`LINE_CHARS`] characters.
fn route_line(spec: &ToolSpec) -> String {
    let summary = first_sentence(&spec.description);
    let line = if summary.is_empty() { format!("- {}", spec.name) } else { format!("- {}: {summary}", spec.name) };
    clip(&line, LINE_CHARS)
}

/// The routing table: tools grouped by server (first-seen order), at most
/// [`TABLE_LINES`] tool lines shared out by each server's size.
pub(crate) fn routing_table(specs: &[(String, ToolSpec)]) -> String {
    let mut servers: Vec<(&str, Vec<&ToolSpec>)> = Vec::new();
    for (server, spec) in specs {
        match servers.iter_mut().find(|(name, _)| *name == server.as_str()) {
            Some((_, list)) => list.push(spec),
            None => servers.push((server.as_str(), vec![spec])),
        }
    }
    let total = specs.len().max(1);
    let mut out = format!("{ROUTING_HEADING}\n{ROUTING_GUIDANCE}\n");
    for (server, list) in servers {
        let quota = if specs.len() <= TABLE_LINES { list.len() } else { (TABLE_LINES * list.len() / total).max(SERVER_MIN_LINES) };
        let _ = writeln!(out, "\n### {server}");
        for spec in list.iter().take(quota) {
            let _ = writeln!(out, "{}", route_line(spec));
        }
        if list.len() > quota {
            let _ = writeln!(out, "- {} more on this server: find them with `mcp_search`.", list.len() - quota);
        }
    }
    out.trim_end().to_owned()
}

/// The MCP tool `name` (or `server_tool` without `mcp__`), if the agent's
/// grant (`allow`; `None`: everything) includes it.
fn find(hub: &McpHub, allow: Option<&McpAllow>, name: &str) -> Result<Arc<McpTool>, String> {
    let name = name.trim();
    let tools = hub.mcp_tools();
    let found = match tools.iter().find(|tool| tool.name == name) {
        Some(tool) => tool.clone(),
        None => {
            let mut suffix = tools.iter().filter(|tool| tool.name.strip_prefix("mcp__") == Some(name));
            match (suffix.next(), suffix.next()) {
                (Some(tool), None) => tool.clone(),
                _ => return Err(format!("There is no MCP tool named `{name}`. Look it up with `mcp_search`.")),
            }
        }
    };
    if allow.is_some_and(|allow| !allow.allows(&found.server, &found.mcp_name)) {
        return Err(format!("`{}` is not one of the MCP tools this agent was given.", found.name));
    }
    Ok(found)
}

fn name_arg(args: &Json) -> Result<&str, String> {
    util::str_arg(args, "name").filter(|name| !name.trim().is_empty()).ok_or_else(|| "`name` is required".to_owned())
}

/// The words of `text` for matching: lowercase alphanumeric runs, names
/// also split at `_` and lower-to-upper case changes, each reduced to a
/// rough stem.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in text.chars() {
        let boundary = !c.is_alphanumeric() || (c.is_uppercase() && previous_lower);
        if boundary && !word.is_empty() {
            out.push(stem(&std::mem::take(&mut word)));
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
    }
    if !word.is_empty() {
        out.push(stem(&word));
    }
    out
}

/// `word` without a common English ending (`issues` → `issu`, `issue` →
/// `issu`, `listing` → `list`), so forms of one word match.
fn stem(word: &str) -> String {
    for ending in ["ing", "ies", "es", "ed", "s", "e"] {
        if let Some(base) = word.strip_suffix(ending)
            && base.chars().count() >= 3
        {
            return base.to_owned();
        }
    }
    word.to_owned()
}

/// A search hit's line: its routing line and its required parameters.
fn hit_line(spec: &ToolSpec) -> String {
    let required: Vec<&str> =
        spec.parameters.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).collect();
    let line = route_line(spec);
    if required.is_empty() { line } else { format!("{line} (requires: {})", required.join(", ")) }
}

/// `mcp_search(query, server?)`.
pub(crate) struct McpSearch {
    hub: Arc<McpHub>,
    allow: Option<Arc<McpAllow>>,
}

impl Tool for McpSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_search".into(),
            description: "Search the MCP tools by keywords (matched against tool names, descriptions and server names). \
                          Lists matching tools with a one-line summary and their required parameters."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords describing what you need" },
                    "server": { "type": "string", "description": "Search only this MCP server's tools" }
                },
                "required": ["query"]
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        let asked = util::str_arg(&args, "query").unwrap_or_default();
        let query = words(asked);
        let server = util::str_arg(&args, "server").map(str::trim).filter(|server| !server.is_empty());
        let tools = self.hub.mcp_tools();
        let mut scored: Vec<(usize, ToolSpec, &McpTool)> = tools
            .iter()
            .filter(|tool| server.is_none_or(|server| tool.server.eq_ignore_ascii_case(server)))
            .filter(|tool| self.allow.as_ref().is_none_or(|allow| allow.allows(&tool.server, &tool.mcp_name)))
            .filter_map(|tool| {
                let spec = tool.spec();
                let name = words(&tool.mcp_name);
                let description = words(&spec.description);
                let server = words(&tool.server);
                let score: usize = query
                    .iter()
                    .map(|word| {
                        let has = |list: &[String]| list.iter().any(|known| known == word || known.starts_with(word.as_str()));
                        4 * usize::from(has(&name)) + 2 * usize::from(has(&description)) + usize::from(has(&server))
                    })
                    .sum();
                (query.is_empty() || score > 0).then_some((score, spec, tool.as_ref()))
            })
            .collect();
        scored.sort_by(|(a, x, _), (b, y, _)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));
        // What the chat shows of it: the tools it found, best first.
        let hits = scored
            .iter()
            .take(SEARCH_RESULTS)
            .map(|(_, _, tool)| McpHit { server: tool.server.clone(), mcp_name: tool.mcp_name.clone(), name: tool.name.clone() })
            .collect();
        let card = ToolCard::Mcp(McpCard::Search { query: asked.trim().to_owned(), hits });
        if scored.is_empty() {
            let mut output = util::ok("No MCP tool matches that. Try other or fewer keywords, or search without `server`.");
            output.details.card = Some(card);
            return output;
        }
        let more = scored.len().saturating_sub(SEARCH_RESULTS);
        let mut text: String = scored.iter().take(SEARCH_RESULTS).map(|(_, spec, _)| hit_line(spec) + "\n").collect();
        if more > 0 {
            let _ = write!(text, "{more} more match; add keywords to narrow the search.");
        }
        let mut output = util::ok(text.trim_end().to_owned());
        output.details.card = Some(card);
        output
    }
}

/// `mcp_describe(name)` or `mcp_describe(names)`.
pub(crate) struct McpDescribe {
    hub: Arc<McpHub>,
    allow: Option<Arc<McpAllow>>,
}

impl Tool for McpDescribe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_describe".into(),
            description: "Show MCP tools' full descriptions and input schemas, so you can call them with `mcp_call`.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "A tool name, e.g. mcp__server_tool" },
                    "names": { "type": "array", "items": { "type": "string" }, "description": "Several tool names at once" }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        let mut names: Vec<&str> = util::str_arg(&args, "name").into_iter().collect();
        names.extend(args.get("names").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str));
        names.retain(|name| !name.trim().is_empty());
        if names.is_empty() {
            return util::err("Give the tool's `name` (or several in `names`).");
        }
        let mut sections = Vec::new();
        let mut failed = 0;
        for name in names.iter().take(DESCRIBE_MAX) {
            match find(&self.hub, self.allow.as_deref(), name) {
                Ok(tool) => {
                    let spec = tool.spec();
                    let schema = serde_json::to_string_pretty(&spec.parameters).unwrap_or_default();
                    sections.push(format!("{}\n\n{}\n\nInput schema:\n```json\n{schema}\n```", spec.name, spec.description.trim()));
                }
                Err(message) => {
                    failed += 1;
                    sections.push(message);
                }
            }
        }
        if names.len() > DESCRIBE_MAX {
            sections.push(format!("Only the first {DESCRIBE_MAX} names are shown; ask for the rest separately."));
        }
        let text = sections.join("\n\n---\n\n");
        if failed == names.len().min(DESCRIBE_MAX) { util::err(text) } else { util::ok(text) }
    }
}

/// `mcp_call(name, arguments)`: checked against the schema, then run as
/// the tool itself (its approval tier, progress and cancellation).
pub(crate) struct McpCall {
    hub: Arc<McpHub>,
    allow: Option<Arc<McpAllow>>,
}

impl Tool for McpCall {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_call".into(),
            description: "Run an MCP tool by name. Look up its parameters with `mcp_describe` first.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The tool's name, e.g. mcp__server_tool" },
                    "arguments": { "type": "object", "description": "The tool's input, matching its schema" }
                },
                "required": ["name"]
            }),
            strict: false,
        }
    }

    /// The called tool's tier (MCP tools are `write`).
    fn tier(&self, args: &Json) -> ToolTier {
        match name_arg(args).and_then(|name| find(&self.hub, self.allow.as_deref(), name)) {
            Ok(tool) => tool.tier(args.get("arguments").unwrap_or(&Json::Null)),
            Err(_) => ToolTier { tier: Tier::Write, override_reason: None },
        }
    }

    /// The target tool, so a rule for `mcp__server_tool` (allow, deny, ask,
    /// a session grant) applies however it is called.
    fn delegate(&self, args: &Json) -> Option<(String, Json)> {
        let tool = name_arg(args).and_then(|name| find(&self.hub, self.allow.as_deref(), name)).ok()?;
        Some((tool.name.clone(), call_arguments(args).unwrap_or_else(|_| json!({}))))
    }

    /// The target's card: its server and what it is sent.
    fn card(&self, args: &Json) -> Option<ToolCard> {
        let tool = name_arg(args).and_then(|name| find(&self.hub, self.allow.as_deref(), name)).ok()?;
        tool.card(&call_arguments(args).unwrap_or_else(|_| json!({})))
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let tool = match name_arg(&args).and_then(|name| find(&self.hub, self.allow.as_deref(), name)) {
            Ok(tool) => tool,
            Err(message) => return util::err(message),
        };
        let arguments = match call_arguments(&args) {
            Ok(arguments) => arguments,
            Err(message) => return util::err(message),
        };
        let spec = tool.spec();
        if let Err(problem) = validate(&arguments, &spec.parameters) {
            return util::err(format!("{problem}. `mcp_describe` shows {}'s parameters.", spec.name));
        }
        tool.run(arguments, cx)
    }
}

/// `arguments` as an object (`{}` when absent; a JSON string is parsed).
fn call_arguments(args: &Json) -> Result<Json, String> {
    match args.get("arguments") {
        None | Some(Json::Null) => Ok(json!({})),
        Some(Json::String(text)) => serde_json::from_str(text).map_err(|error| format!("`arguments` is not valid JSON: {error}")),
        Some(value) => Ok(value.clone()),
    }
}

fn type_matches(kind: &str, value: &Json) -> bool {
    match kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

/// Check `arguments` against the parts of `schema` models get wrong most:
/// an object, required properties present, property types (`type`
/// strings or lists, `enum`), nested objects and array items, and unknown
/// properties where the schema forbids them. Schema features this doesn't
/// know are accepted.
pub(crate) fn validate(arguments: &Json, schema: &Json) -> Result<(), String> {
    if !arguments.is_object() {
        return Err("`arguments` must be an object".into());
    }
    check(arguments, schema, "", 0, Names { root: "arguments", item: "argument" })
}

/// [`validate`]'s checks for a tool's structured result against its output
/// schema (any JSON value).
pub(crate) fn validate_result(result: &Json, schema: &Json) -> Result<(), String> {
    check(result, schema, "", 0, Names { root: "result", item: "field" })
}

/// How messages name the checked value and its parts.
#[derive(Clone, Copy)]
struct Names {
    root: &'static str,
    item: &'static str,
}

/// How deep [`validate`] follows nested schemas.
const MAX_DEPTH: usize = 8;

fn check(value: &Json, schema: &Json, path: &str, depth: usize, names: Names) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let Names { root, item } = names;
    let named = |path: &str| if path.is_empty() { format!("`{root}`") } else { format!("{item} `{path}`") };
    let ok = match schema.get("type") {
        Some(Json::String(kind)) => type_matches(kind, value),
        Some(Json::Array(kinds)) => kinds.iter().filter_map(Json::as_str).any(|kind| type_matches(kind, value)),
        _ => true,
    };
    if !ok {
        return Err(format!("{} should be {}", named(path), schema["type"]));
    }
    if let Some(options) = schema.get("enum").and_then(Json::as_array)
        && !options.contains(value)
    {
        let options: Vec<String> = options.iter().map(Json::to_string).collect();
        return Err(format!("{} should be one of {}", named(path), options.join(", ")));
    }
    let child = |key: &str| if path.is_empty() { key.to_owned() } else { format!("{path}.{key}") };
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Json::as_object);
        for required in schema.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str) {
            if object.get(required).is_none_or(Json::is_null) {
                return Err(format!("missing required {item} `{}`", child(required)));
            }
        }
        for (key, item_value) in object {
            match properties.and_then(|properties| properties.get(key)) {
                Some(property) => check(item_value, property, &child(key), depth + 1, names)?,
                None if schema.get("additionalProperties") == Some(&Json::Bool(false)) => {
                    return Err(format!("unknown {item} `{}`", child(key)));
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(schema)) = (value.as_array(), schema.get("items").filter(|items| items.is_object())) {
        for (index, item) in items.iter().enumerate() {
            check(item, schema, &format!("{}[{index}]", if path.is_empty() { root } else { path }), depth + 1, names)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn spec(name: &str, description: &str, properties: Json) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters: json!({ "type": "object", "properties": properties }),
            strict: false,
        }
    }

    #[test]
    fn the_routing_table_is_compact_and_capped() {
        let mut specs: Vec<(String, ToolSpec)> = (0..200)
            .map(|n| {
                (
                    "apollo".to_owned(),
                    spec(&format!("mcp__apollo_tool{n:03}"), &format!("Search contacts number {n}. Long detail follows."), json!({})),
                )
            })
            .collect();
        specs.extend((0..100).map(|n| ("ida".to_owned(), spec(&format!("mcp__ida_fn{n:03}"), &"x".repeat(300), json!({})))));
        let table = routing_table(&specs);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], ROUTING_HEADING);
        assert_eq!(lines[1], ROUTING_GUIDANCE);
        assert!(lines.contains(&"### apollo") && lines.contains(&"### ida"));
        assert!(lines.contains(&"- mcp__apollo_tool000: Search contacts number 0."));
        assert!(lines.contains(&"- 100 more on this server: find them with `mcp_search`."), "apollo keeps 2/3 of 150 lines");
        assert!(lines.contains(&"- 50 more on this server: find them with `mcp_search`."));
        let tool_lines: Vec<&&str> = lines.iter().filter(|line| line.starts_with("- mcp__")).collect();
        assert!(tool_lines.iter().all(|line| line.chars().count() <= LINE_CHARS + 1));
        assert!(tool_lines.iter().any(|line| line.ends_with('…')));
        assert_eq!(tool_lines.len(), 150);
    }

    #[test]
    fn arguments_are_checked_against_the_schema() {
        let schema = json!({
            "type": "object",
            "properties": {
                "q": { "type": "string" },
                "n": { "type": ["integer", "null"] },
                "mode": { "enum": ["fast", "slow"] },
                "filter": { "type": "object", "properties": { "since": { "type": "string" } }, "required": ["since"] },
                "ids": { "type": "array", "items": { "type": "integer" } },
                "odd": { "anyOf": [{ "type": "string" }, { "type": "number" }] }
            },
            "required": ["q"],
            "additionalProperties": false
        });
        assert_eq!(validate(&json!({"q": "x", "n": 3, "mode": "fast", "ids": [1, 2], "odd": true}), &schema), Ok(()));
        assert_eq!(validate(&json!({"n": 3}), &schema).unwrap_err(), "missing required argument `q`");
        assert_eq!(validate(&json!({"q": 1}), &schema).unwrap_err(), "argument `q` should be \"string\"");
        assert_eq!(validate(&json!({"q": "x", "z": 1}), &schema).unwrap_err(), "unknown argument `z`");
        assert_eq!(validate(&json!([1]), &schema).unwrap_err(), "`arguments` must be an object");
        assert_eq!(
            validate(&json!({"q": "x", "mode": "warp"}), &schema).unwrap_err(),
            "argument `mode` should be one of \"fast\", \"slow\""
        );
        assert_eq!(validate(&json!({"q": "x", "filter": {}}), &schema).unwrap_err(), "missing required argument `filter.since`");
        assert_eq!(validate(&json!({"q": "x", "ids": [1, "2"]}), &schema).unwrap_err(), "argument `ids[1]` should be \"integer\"");
    }

    #[test]
    fn budget_counts_names_descriptions_and_schemas() {
        let small = spec("mcp__a_b", &"d".repeat(400), json!({}));
        assert_eq!(
            spec_tokens(&small),
            estimate_tokens("mcp__a_b") + estimate_tokens(&"d".repeat(400)) + estimate_tokens(&small.parameters.to_string())
        );
        assert_eq!(first_sentence("Find people.  Also\ncompanies. More"), "Find people.");
        // Words, digit groups and punctuation runs, as a byte-pair tokenizer splits them.
        assert_eq!(estimate_tokens("Find the people"), 3);
        assert_eq!(estimate_tokens("20251125"), 3);
        assert_eq!(estimate_tokens(r#"{"type":"object"}"#), 6);
        assert_eq!(estimate_tokens("a\nb"), 3);
        assert_eq!(estimate_tokens("über"), 2);
        assert_eq!(direct_budget(0), DIRECT_BUDGET_TOKENS);
        assert_eq!(direct_budget(200_000), 6_000);
        assert_eq!(direct_budget(32_000), BUDGET_MIN);
        assert_eq!(direct_budget(2_000_000), BUDGET_MAX);
    }

    #[test]
    fn search_words_split_names_and_stem() {
        assert_eq!(words("createIssue list_pull_requests"), ["creat", "issu", "list", "pull", "request"]);
        assert_eq!(words("Issues"), words("issue"));
    }
}
