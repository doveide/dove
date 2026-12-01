//! The Duo Workflow Service's message shapes: the `startRequest` (inline
//! ambient flow, MCP tool list, conversation goal), the checkpoints and
//! actions the server streams back, and `actionResponse`s.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use crate::types::{Content, Context, Json, Message, ToolResultMessage, ToolSpec};

pub(crate) const WORKFLOW_DEFINITION: &str = "ambient";
pub(crate) const CLIENT_TYPE: &str = "node-websocket";
pub(crate) const LANGUAGE_SERVER_VERSION: &str = "8.104.0";
const CLIENT_CAPABILITIES: [&str; 5] =
    ["incremental_streaming", "read_file_chunked", "shell_command", "command_timeout", "tool_call_approval"];
const INLINE_AGENT_NAME: &str = "dove_agent";
const INLINE_PROMPT_ID: &str = "dove_inline_prompt";
/// `on_agent_reasoning` makes the server tag pre-tool-call commentary as
/// `message_sub_type: "reasoning"`; an inline flow opts in explicitly.
const INLINE_UI_LOG_EVENTS: [&str; 4] =
    ["on_agent_reasoning", "on_agent_final_answer", "on_tool_execution_success", "on_tool_execution_failed"];
const ACTION_NAMES: [&str; 2] = ["runMCPTool", "run_mcp_tool"];
/// The MCP server name dove's tools are advertised under.
const SERVER_NAME: &str = "dove";
const CHATML_START: &str = "<|im_start|>";
const CHATML_END: &str = "<|im_end|>";
/// Tells the model the goal's ChatML / `<ran>` markers are a record, not
/// syntax to emit.
const CHATML_HISTORY_NOTE: &str = "The task below is a transcript of the conversation so far, written as a plain-text log. Turn boundaries (`<|im_start|>role` … `<|im_end|>`) and any `<ran NAME>{…}</ran>` / `<ran:result>` entries inside it are a RECORD of what already happened — past tool calls and their results. They are not a syntax for you to emit. To call a tool, use your normal structured tool-calling channel; never write `<ran …>`, `<tool_call>`, `<|im_start|>`, or similar markers as your own output.";

/// Rendered-goal byte zones: below `SOFT` send normally; from `SOFT` try once
/// and call a failure an overflow; from `HARD` don't spend the request.
pub(crate) const GOAL_SOFT_OVERFLOW_BYTES: usize = 1_048_576;
pub(crate) const GOAL_HARD_OVERFLOW_BYTES: usize = 2_000_000;

/// "prompt is too long" is one of dove's context-overflow patterns, so the
/// session compacts instead of failing.
pub(crate) fn goal_overflow_message(bytes: usize) -> String {
    format!(
        "prompt is too long: {bytes} bytes exceeds the GitLab Duo Agent goal byte budget (soft {GOAL_SOFT_OVERFLOW_BYTES}, hard {GOAL_HARD_OVERFLOW_BYTES})"
    )
}

// ----- ids and URLs -----------------------------------------------------------

/// `gid://gitlab/Group/123` → `123`.
pub(crate) fn rest_namespace_id(id: &str) -> String {
    for prefix in ["gid://gitlab/Group/", "gid://gitlab/Namespace/"] {
        if let Some(number) = id.strip_prefix(prefix).filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())) {
            return number.to_owned();
        }
    }
    id.to_owned()
}

/// `123` → `gid://gitlab/Group/123`.
pub(crate) fn graphql_namespace_id(id: &str) -> String {
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) { format!("gid://gitlab/Group/{id}") } else { id.to_owned() }
}

pub(crate) fn normalize_base(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() { "https://gitlab.com".to_owned() } else { trimmed.to_owned() }
}

/// A path on the instance, keeping a relative install path
/// (`https://host/gitlab`).
pub(crate) fn api_url(base: &str, path: &str) -> String {
    format!("{}{path}", normalize_base(base))
}

/// The workflow socket: the Duo Workflow Service host's root when
/// `direct_access` handed one out, else the instance's `/api/v4/ai/duo_workflows/ws`.
pub(crate) struct SocketTarget<'a> {
    pub project_id: Option<&'a str>,
    pub namespace_id: Option<&'a str>,
    pub root_namespace_id: Option<&'a str>,
    pub model_ref: Option<&'a str>,
    pub workflow_definition: &'a str,
    pub service_endpoint: bool,
}

pub(crate) fn socket_url(base: &str, target: &SocketTarget<'_>) -> String {
    let base = normalize_base(base);
    let mut url = if target.service_endpoint {
        let origin_end = base.find("://").map_or(0, |at| at + 3);
        let origin_end = base[origin_end..].find('/').map_or(base.len(), |at| origin_end + at);
        format!("{}/", &base[..origin_end])
    } else {
        format!("{base}/api/v4/ai/duo_workflows/ws")
    };
    if let Some(rest) = url.strip_prefix("http://") {
        url = format!("ws://{rest}");
    } else if let Some(rest) = url.strip_prefix("https://") {
        url = format!("wss://{rest}");
    }
    let mut query: Vec<(&str, String)> = Vec::new();
    if let Some(project) = target.project_id {
        query.push(("project_id", project.to_owned()));
    }
    if let Some(namespace) = target.namespace_id.filter(|_| !target.service_endpoint) {
        query.push(("namespace_id", rest_namespace_id(namespace)));
    }
    if let Some(root) = target.root_namespace_id {
        query.push(("root_namespace_id", rest_namespace_id(root)));
    }
    if let Some(model) = target.model_ref {
        query.push(("user_selected_model_identifier", model.to_owned()));
    }
    query.push(("workflow_definition", target.workflow_definition.to_owned()));
    let encoded = crate::auth::oauth::form_encode(query.iter().map(|(key, value)| (*key, value.as_str())));
    format!("{url}?{encoded}")
}

pub(crate) fn socket_headers(
    token: &str,
    origin_base: &str,
    project_id: Option<&str>,
    namespace_id: Option<&str>,
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let base = normalize_base(origin_base);
    let origin_end = base.find("://").map_or(0, |at| at + 3);
    let origin = &base[..base[origin_end..].find('/').map_or(base.len(), |at| origin_end + at)];
    let mut headers: Vec<(String, String)> = extra.to_vec();
    let mut set = |name: &str, value: String| {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push((name.to_owned(), value));
    };
    set("authorization", format!("Bearer {token}"));
    set("x-gitlab-client-type", CLIENT_TYPE.to_owned());
    set("x-gitlab-language-server-version", LANGUAGE_SERVER_VERSION.to_owned());
    set("user-agent", format!("unknown/unknown unknown/unknown gitlab-language-server/{LANGUAGE_SERVER_VERSION}"));
    set("origin", origin.to_owned());
    if let Some(project) = project_id {
        set("x-gitlab-project-id", project.to_owned());
    }
    if let Some(namespace) = namespace_id {
        set("x-gitlab-namespace-id", rest_namespace_id(namespace));
        set("x-gitlab-root-namespace-id", rest_namespace_id(namespace));
    }
    headers
}

// ----- the start request ------------------------------------------------------

pub(crate) struct StartOptions<'a> {
    pub workflow_id: &'a str,
    pub model_ref: &'a str,
    pub project_id: Option<&'a str>,
    pub namespace_id: Option<&'a str>,
    pub workflow_definition: &'a str,
    pub tools: &'a [ToolSpec],
}

/// `startRequest`: the inline flow carries dove's system prompt, the goal
/// the conversation, and dove's tools ride as preapproved MCP tools.
pub(crate) fn start_request(ctx: &Context, options: &StartOptions<'_>) -> anyhow::Result<Json> {
    let mut metadata = serde_json::Map::new();
    metadata.insert("environment".into(), json!("ide"));
    metadata.insert("client_type".into(), json!(CLIENT_TYPE));
    if let Some(project) = options.project_id {
        metadata.insert("projectId".into(), json!(project));
    }
    if let Some(namespace) = options.namespace_id {
        metadata.insert("namespaceId".into(), json!(rest_namespace_id(namespace)));
        metadata.insert("rootNamespaceId".into(), json!(rest_namespace_id(namespace)));
    }
    metadata.insert("selectedModelIdentifier".into(), json!(options.model_ref));
    let tools: Vec<Json> = options.tools.iter().map(mcp_tool).collect();
    let names: Vec<&str> = options.tools.iter().map(|tool| tool.name.as_str()).collect();
    Ok(json!({
        "workflowID": options.workflow_id,
        "clientVersion": "1.0",
        "workflowDefinition": options.workflow_definition,
        "goal": goal(&ctx.messages),
        "workflowMetadata": Json::Object(metadata).to_string(),
        "additional_context": [],
        "clientCapabilities": CLIENT_CAPABILITIES,
        "mcpTools": tools,
        "preapproved_tools": names,
        "flowConfigSchemaVersion": "v1",
        "flowConfig": inline_flow_config(&sanitize_flow_prompt(&system_prompt(ctx))?),
    }))
}

/// The start request after an approval pause: no goal, the approval given.
pub(crate) fn approval_start_request(start: &Json) -> Json {
    let mut start = start.clone();
    start["goal"] = json!("");
    start["additional_context"] = json!([]);
    start["approval"] = json!({ "approval": {} });
    start
}

/// The tool under its bare name: the server registers the wire name as is.
fn mcp_tool(tool: &ToolSpec) -> Json {
    let schema = if tool.parameters.is_object() {
        tool.parameters.clone()
    } else {
        json!({ "type": "object", "properties": {}, "required": [] })
    };
    json!({
        "name": tool.name,
        "originalToolName": tool.name,
        "serverName": SERVER_NAME,
        "description": tool.description,
        "inputSchema": schema.to_string(),
        "isApproved": true,
    })
}

/// One agent component whose system slot is dove's system prompt; MCP tools
/// attach from the start request; the user slot is the goal.
pub(crate) fn inline_flow_config(system: &str) -> Json {
    json!({
        "version": "v1",
        "environment": "ambient",
        "flow": { "entry_point": INLINE_AGENT_NAME },
        "components": [{
            "name": INLINE_AGENT_NAME,
            "type": "AgentComponent",
            "prompt_id": INLINE_PROMPT_ID,
            "toolset": [],
            "inputs": [{ "from": "context:goal", "as": "goal" }],
            "ui_log_events": INLINE_UI_LOG_EVENTS,
        }],
        "routers": [{ "from": INLINE_AGENT_NAME, "to": "end" }],
        "prompts": [{
            "name": INLINE_PROMPT_ID,
            "prompt_id": INLINE_PROMPT_ID,
            "unit_primitives": ["duo_agent_platform"],
            "prompt_template": { "system": system, "user": "{{goal}}", "placeholder": "history" },
        }],
    })
}

fn system_prompt(ctx: &Context) -> String {
    let base = ctx.system.iter().map(|block| block.trim()).filter(|block| !block.is_empty()).collect::<Vec<_>>().join("\n\n");
    if history(&ctx.messages).len() <= 1 {
        return base;
    }
    if base.is_empty() { CHATML_HISTORY_NOTE.to_owned() } else { format!("{base}\n\n{CHATML_HISTORY_NOTE}") }
}

// ----- flow prompt sanitizing -------------------------------------------------

const TAG_WS: &str = r"[\s\x1c-\x1f\x85]";

struct TagPatterns {
    tag: &'static str,
    plain: Regex,
    escaped: Regex,
}

static TAG_PATTERNS: LazyLock<Vec<TagPatterns>> = LazyLock::new(|| {
    ["goal", "system", "truncated_tool_output", "truncation_notice"]
        .into_iter()
        .map(|tag| {
            let name: String = tag
                .chars()
                .map(|c| match c {
                    's' => "[sſ]".to_owned(),
                    'i' => "[iıİ]".to_owned(),
                    other => regex::escape(&other.to_string()),
                })
                .collect();
            TagPatterns {
                tag,
                plain: Regex::new(&format!("(?iu)<{TAG_WS}*(/?){TAG_WS}*{name}{TAG_WS}*>")).expect("tag pattern"),
                escaped: Regex::new(&format!(r"(?iu)\\{{1,2}}u003c{TAG_WS}*(/?){TAG_WS}*{name}{TAG_WS}*\\{{1,2}}u003e"))
                    .expect("escaped tag pattern"),
            }
        })
        .collect()
});
static ESCAPED_TAG_CHARS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\\udb40\\ud[c-f][0-9a-f]{2}").expect("pattern"));
static HTML_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<!--[\s\S]*?-->").expect("pattern"));
static COMMENT_OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\\+u003c!--|<!--").expect("pattern"));
static MARKDOWN_COMMENT_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[(?://|comment)\]:").expect("pattern"));
static MARKDOWN_COMMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(^|\\n|\n)\s*\[(?://|comment)\]:\s*(?:<[^>]*>|#|\S*)\s*\((?:[^)\\]|\\.)*\)"#).expect("pattern")
});
static MARKDOWN_COMMENT_LABEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\[(//|comment)\]:").expect("pattern"));

/// The service rejects (WebSocket 4400) an inline flow whose prompt its own
/// sanitizers would change, so apply its rewrites first, to a fixed point:
/// Unicode tag characters, HTML comments, markdown comments, and the
/// `<goal>`/`<system>`/… tags it reserves.
pub(crate) fn sanitize_flow_prompt(prompt: &str) -> anyhow::Result<String> {
    let mut text = prompt.to_owned();
    for _ in 0..text.len() + 2 {
        let mut next: String = text
            .chars()
            .filter(|c| !matches!(u32::from(*c), 0xE0000..=0xE007F | 0xE0100..=0xE01EF))
            .collect();
        next = ESCAPED_TAG_CHARS.replace_all(&next, "").into_owned();
        next = HTML_COMMENT.replace_all(&next, "").into_owned();
        next = COMMENT_OPEN.replace_all(&next, "&lt;!--").into_owned();
        if MARKDOWN_COMMENT_MARKER.is_match(&next) {
            next = MARKDOWN_COMMENT.replace_all(&next, "$1").into_owned();
            next = MARKDOWN_COMMENT_LABEL.replace_all(&next, "[$1]\u{200b}:").into_owned();
        }
        for pattern in TAG_PATTERNS.iter() {
            let tag = pattern.tag;
            next = pattern.plain.replace_all(&next, |caps: &regex::Captures<'_>| format!("&lt;{}{tag}&gt;", &caps[1])).into_owned();
            next = pattern.escaped.replace_all(&next, |caps: &regex::Captures<'_>| format!("&lt;{}{tag}&gt;", &caps[1])).into_owned();
        }
        if next == text {
            return Ok(text);
        }
        text = next;
    }
    anyhow::bail!("GitLab Duo flow prompt sanitization did not converge")
}

// ----- the goal transcript ----------------------------------------------------

#[derive(Debug, PartialEq)]
pub(crate) enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Turn {
    pub role: Role,
    pub content: String,
    /// `(name, arguments)` of an assistant turn's calls.
    pub calls: Vec<(String, Json)>,
    pub is_error: bool,
}

fn content_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.clone()),
            Content::Image { mime_type, .. } => Some(format!("[{mime_type} image]")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The whole conversation as flat, equal-weight turns.
pub(crate) fn history(messages: &[Message]) -> Vec<Turn> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => {
                let content = content_text(&user.content);
                (!content.is_empty()).then_some(Turn { role: Role::User, content, calls: Vec::new(), is_error: false })
            }
            Message::ToolResult(result) => {
                Some(Turn { role: Role::Tool, content: content_text(&result.content), calls: Vec::new(), is_error: result.is_error })
            }
            Message::Assistant(assistant) => {
                let content = assistant
                    .content
                    .iter()
                    .map(|block| match block {
                        Content::Text { text, .. } => text.as_str(),
                        _ => "",
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let calls: Vec<(String, Json)> = assistant
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::ToolCall { name, arguments, .. } => {
                            // `i` is per-call intent narration; dead weight on replay.
                            let mut arguments = arguments.clone();
                            if let Json::Object(map) = &mut arguments {
                                map.remove("i");
                            }
                            Some((name.clone(), arguments))
                        }
                        _ => None,
                    })
                    .collect();
                (!content.is_empty() || !calls.is_empty())
                    .then_some(Turn { role: Role::Assistant, content, calls, is_error: false })
            }
        })
        .collect()
}

/// The latest user turn's text.
pub(crate) fn latest_user_prompt(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User(user) => Some(content_text(&user.content)),
            _ => None,
        })
        .unwrap_or_default()
}

/// A lone turn goes as bare text; a real conversation as literal ChatML
/// whose past calls read as `<ran NAME>{args}</ran>` records.
pub(crate) fn goal(messages: &[Message]) -> String {
    let turns = history(messages);
    if turns.len() <= 1 {
        return latest_user_prompt(messages);
    }
    turns.iter().map(render_turn).collect::<Vec<_>>().join("\n")
}

fn render_turn(turn: &Turn) -> String {
    let (role, body) = match turn.role {
        Role::User => ("user", format!("{}\n", turn.content)),
        Role::Tool => {
            let status = if turn.is_error { " status=error" } else { "" };
            ("tool", format!("<ran:result{status}>\n{}\n", turn.content))
        }
        Role::Assistant => {
            let mut parts: Vec<String> = Vec::new();
            if !turn.content.is_empty() {
                parts.push(turn.content.clone());
            }
            for (name, arguments) in &turn.calls {
                parts.push(format!("<ran {name}>{arguments}</ran>"));
            }
            ("assistant", format!("{}\n", parts.join("\n")))
        }
    };
    format!("{CHATML_START}{role}\n{body}{CHATML_END}")
}

// ----- what the server sends --------------------------------------------------

fn record<'a>(value: &'a Json, key: &str) -> Option<&'a Json> {
    value.get(key).filter(|nested| nested.is_object())
}

/// A string or number field as text.
pub(crate) fn text_field(value: &Json, key: &str) -> Option<String> {
    match value.get(key)? {
        Json::String(text) => Some(text.clone()),
        Json::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn non_empty_field(value: &Json, key: &str) -> Option<String> {
    text_field(value, key).filter(|text| !text.trim().is_empty())
}

/// An event's workflow status.
pub(crate) fn status(event: &Json) -> Option<String> {
    text_field(event, "status")
        .or_else(|| record(event, "workflowStatus").and_then(|nested| text_field(nested, "status")))
        .or_else(|| record(event, "newCheckpoint").and_then(|nested| text_field(nested, "status")))
}

#[derive(Debug, PartialEq)]
pub(crate) enum EntryKind {
    Text,
    Thinking,
    Boundary,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Entry {
    pub kind: EntryKind,
    pub key: String,
    pub content: String,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Checkpoint {
    pub entries: Vec<Entry>,
    /// Bytes of the raw checkpoint: identical across tool boundaries of a
    /// stalled workflow.
    pub content_length: usize,
    /// `(used, window)` of the busiest agent's context.
    pub context_usage: Option<(u64, u64)>,
}

/// The `ui_chat_log` snapshot of a checkpoint event: agent text, reasoning,
/// and request/tool boundaries.
pub(crate) fn checkpoint(event: &Json) -> Option<Checkpoint> {
    let action = record(event, "action");
    let checkpoint = action
        .and_then(|action| record(action, "newCheckpoint"))
        .or_else(|| record(event, "newCheckpoint"))
        .or_else(|| record(event, "checkpoint"))?;
    let usage = [Some(event), action, Some(checkpoint)].into_iter().flatten().find_map(context_usage);
    let direct = ["message", "text", "content"]
        .iter()
        .find_map(|key| text_field(checkpoint, key))
        .or_else(|| record(checkpoint, "checkpoint").and_then(|nested| text_field(nested, "message").or_else(|| text_field(nested, "text"))));
    if let Some(text) = direct {
        return Some(Checkpoint {
            content_length: text.len(),
            entries: vec![Entry { kind: EntryKind::Text, key: "direct:text".into(), content: text }],
            context_usage: usage,
        });
    }
    let raw = text_field(checkpoint, "checkpoint");
    if let Some(mut parsed) = raw.as_deref().and_then(chat_log_entries) {
        parsed.context_usage = usage;
        return Some(parsed);
    }
    usage.map(|usage| Checkpoint { context_usage: Some(usage), ..Checkpoint::default() })
}

fn context_usage(source: &Json) -> Option<(u64, u64)> {
    let agents = record(source, "agent_context_usage")?.as_object()?;
    let read = |value: &Json| -> Option<(u64, u64)> {
        let used = value.get("total_tokens")?.as_f64().filter(|n| *n >= 0.0)?;
        let window = value.get("max_tokens")?.as_f64().filter(|n| *n > 0.0)?;
        Some((used as u64, window as u64))
    };
    ["Chat Agent", "context_builder"]
        .iter()
        .find_map(|name| agents.get(*name).and_then(read))
        .or_else(|| agents.values().find_map(read))
}

fn chat_log_entries(raw: &str) -> Option<Checkpoint> {
    let parsed: Json = serde_json::from_str(raw).ok()?;
    let log = parsed.get("channel_values")?.get("ui_chat_log")?.as_array()?;
    let mut entries = Vec::new();
    for (index, entry) in log.iter().enumerate() {
        match text_field(entry, "message_type").as_deref() {
            Some("agent") => {
                let Some(content) = non_empty_field(entry, "content") else { continue };
                let reasoning = text_field(entry, "message_sub_type").as_deref() == Some("reasoning");
                let key = match text_field(entry, "message_id") {
                    Some(id) => format!("agent:{id}"),
                    None if reasoning => format!("reasoning:{index}"),
                    None => format!("agent:{index}"),
                };
                entries.push(Entry { kind: if reasoning { EntryKind::Thinking } else { EntryKind::Text }, key, content });
            }
            Some("request" | "tool") => entries.push(Entry { kind: EntryKind::Boundary, key: String::new(), content: String::new() }),
            _ => {}
        }
    }
    Some(Checkpoint { entries, content_length: raw.len(), context_usage: None })
}

/// A tool the server asks dove to run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Action {
    pub request_id: String,
    pub name: String,
    pub args: Json,
}

/// The action an event carries, if any. Every executor action has a
/// `requestID` that must be echoed back, so one without is a protocol error.
pub(crate) fn action(event: &Json) -> anyhow::Result<Option<Action>> {
    let wrapped = ["action", "workflowAction", "toolCall"].iter().find_map(|key| record(event, key));
    if let Some(wrapped) = wrapped {
        if record(wrapped, "newCheckpoint").is_some() {
            return Ok(None);
        }
        let Some(name) = ["name", "action", "type"].iter().find_map(|key| text_field(wrapped, key)).or_else(|| text_field(event, "actionName"))
        else {
            return Ok(None);
        };
        let request_id = ["requestID", "requestId", "id"]
            .iter()
            .find_map(|key| text_field(wrapped, key))
            .or_else(|| text_field(event, "requestID"))
            .or_else(|| text_field(event, "requestId"));
        let request_id = require_request_id(request_id, &name, wrapped)?;
        let args = record(wrapped, "args").or_else(|| record(wrapped, "arguments")).unwrap_or(wrapped);
        return Ok(Some(Action { args: with_tool_call_id(args, &request_id), request_id, name }));
    }
    for name in ACTION_NAMES {
        if let Some(args) = record(event, name) {
            let request_id = text_field(event, "requestID").or_else(|| text_field(event, "requestId"));
            let request_id = require_request_id(request_id, name, event)?;
            return Ok(Some(Action { args: with_tool_call_id(args, &request_id), request_id, name: name.to_owned() }));
        }
    }
    Ok(None)
}

fn require_request_id(id: Option<String>, name: &str, source: &Json) -> anyhow::Result<String> {
    match id.filter(|id| !id.is_empty()) {
        Some(id) => Ok(id),
        None => {
            let keys: Vec<&str> = source.as_object().map(|map| map.keys().map(String::as_str).take(20).collect()).unwrap_or_default();
            anyhow::bail!("GitLab Duo Workflow action \"{name}\" missing requestID (keys: {})", keys.join(", "))
        }
    }
}

fn with_tool_call_id(args: &Json, request_id: &str) -> Json {
    let mut args = if args.is_object() { args.clone() } else { json!({}) };
    if !args.get("toolCallId").is_some_and(Json::is_string) && !args.get("tool_call_id").is_some_and(Json::is_string) {
        args["toolCallId"] = json!(request_id);
        args["tool_call_id"] = json!(request_id);
    }
    args
}

/// The dove tool call an action maps to: MCP calls name one of dove's tools
/// (an `mcp__…__` prefix stripped) with JSON (or JSON text) arguments.
pub(crate) fn tool_call(action: &Action) -> (String, Json) {
    if !ACTION_NAMES.contains(&action.name.as_str()) {
        return (action.name.clone(), action.args.clone());
    }
    let raw = ["toolName", "tool_name", "name"].iter().find_map(|key| non_empty_field(&action.args, key)).unwrap_or_default();
    let name = match raw.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        Some((_, tool)) => tool.to_owned(),
        None => raw,
    };
    let arguments = match action.args.get("args").or_else(|| action.args.get("arguments")) {
        Some(Json::String(text)) => serde_json::from_str::<Json>(text).ok().filter(Json::is_object).unwrap_or_else(|| json!({})),
        Some(value) if value.is_object() => value.clone(),
        _ => json!({}),
    };
    (name, arguments)
}

/// `actionResponse` with a tool's result as plain text.
pub(crate) fn action_response(request_id: &str, result: &ToolResultMessage) -> Json {
    let text = content_text(&result.content);
    let plain = if result.is_error { json!({ "error": text }) } else { json!({ "response": text }) };
    json!({ "actionResponse": { "requestID": request_id, "plainTextResponse": plain } })
}
