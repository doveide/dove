//! The Cursor run request: conversation history as Cursor's blob-addressed
//! `ConversationStateStructure`, the action, the model, and the request
//! context (rules and MCP tool definitions) the server asks for.
//!
//! Cursor's server builds the model prompt from `rootPromptMessagesJson`
//! (Vercel-AI-SDK-shaped JSON messages); `turns` is display metadata. Every
//! entry is a blob id (SHA-256 of its bytes) the server fetches back through
//! `getBlobArgs`, so a request stores each entry in the conversation's blob
//! store first.
//!
//! History always rebuilds from the transcript: Cursor's own server records
//! of earlier turns aren't replayed (dove's messages do not carry them).

use std::collections::HashMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    PROVIDER_IDENTIFIER,
    proto::{Enc, Msg, encode_json_value},
};
use crate::{
    providers::{hex, uuid_v4},
    types::{Content, Context, Json, Message, Model, ToolResultMessage, ToolSpec},
};

/// Blob id → bytes; ids are the SHA-256 of the bytes.
pub(crate) type Blobs = HashMap<Vec<u8>, Vec<u8>>;

/// Store `data` and return its id.
pub(crate) fn store_blob(blobs: &mut Blobs, data: Vec<u8>) -> Vec<u8> {
    let id = Sha256::digest(&data).to_vec();
    blobs.insert(id.clone(), data);
    id
}

/// Cursor's tool-call id charset.
pub(crate) fn normalize_call_id(id: &str) -> String {
    id.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' }).take(64).collect()
}

/// The wire identity of the requested model.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WireModel {
    /// `requestedModel.modelId`.
    pub model_id: String,
    /// `modelDetails.modelId` (the account-usable slug).
    pub details_id: String,
    pub parameters: Vec<(String, String)>,
    pub max_mode: bool,
}

/// What [`build`] produced.
pub(crate) struct Built {
    /// The encoded `AgentClientMessage { runRequest }`.
    pub message: Vec<u8>,
    /// The `ConversationStateStructure` sent, cached as the conversation's
    /// state until a checkpoint replaces it.
    pub state: Vec<u8>,
}

/// System prompts, normalized: blank ones dropped.
fn system_prompts(ctx: &Context) -> Vec<&str> {
    ctx.system.iter().map(String::as_str).filter(|prompt| !prompt.trim().is_empty()).collect()
}

/// Build the run request for `messages` (already through
/// [`crate::providers::prepare_messages`]).
pub(crate) fn build(
    model: &Model,
    ctx: &Context,
    messages: &[Message],
    conversation_id: &str,
    blobs: &mut Blobs,
    cached_state: Option<&[u8]>,
    wire: &WireModel,
) -> Built {
    let system = system_prompts(ctx);
    let system_ids: Vec<Vec<u8>> = if system.is_empty() {
        vec![store_blob(blobs, json!({"role": "system", "content": "You are a helpful assistant."}).to_string().into_bytes())]
    } else {
        system
            .iter()
            .map(|content| store_blob(blobs, json!({"role": "system", "content": content}).to_string().into_bytes()))
            .collect()
    };

    // The trailing user message rides in the action; anything else
    // (trailing tool results) is a resume over the full history.
    let active = match messages.last() {
        Some(Message::User(user)) => Some(user),
        _ => None,
    };
    let history_end = if active.is_some() { messages.len() - 1 } else { messages.len() };
    let history = &messages[..history_end];

    let tool_results: HashMap<&str, &ToolResultMessage> = history
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some((result.tool_call_id.as_str(), result)),
            _ => None,
        })
        .collect();
    let paired: std::collections::HashSet<&str> = history
        .iter()
        .flat_map(|message| match message {
            Message::Assistant(assistant) => assistant.content.as_slice(),
            _ => &[],
        })
        .filter_map(|block| match block {
            Content::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();

    let turns = conversation_turns(history, blobs, model, &tool_results, &paired);
    let mut root = root_prompt_messages(history, &system_ids, blobs, model, &tool_results, &paired);
    // With history the server keeps the client's entries verbatim and drops
    // the rules it would build from the request context, so they ride here.
    if root.len() > system_ids.len() && !system.is_empty() {
        let rules = json!({"role": "user", "content": format!("<rules>\n{}\n</rules>", system.join("\n\n"))});
        let id = store_blob(blobs, rules.to_string().into_bytes());
        root.insert(system_ids.len(), id);
    }

    let state = conversation_state(cached_state, &system_ids, &root, &turns);

    let mut action = Enc::new();
    match active.filter(|user| {
        user.content.iter().any(|block| match block {
            Content::Text { text, .. } => !text.trim().is_empty(),
            Content::Image { .. } => true,
            _ => false,
        })
    }) {
        Some(user) => {
            action.message(1, |user_action| {
                user_action.message(1, |message| write_user_message(message, &user.content, &uuid_v4()));
            });
        }
        None => {
            action.message(2, |_| {});
        }
    }

    let mut run = Enc::new();
    run.bytes_always(1, &state).bytes_always(2, &action.finish());
    run.message(3, |details| {
        details.string(1, &wire.details_id).string(3, &model.id).string(4, &model.name);
        if wire.max_mode {
            details.bool_always(7, true);
        }
    });
    run.string_always(5, conversation_id);
    run.message(9, |requested| {
        requested.string(1, &wire.model_id).bool(2, wire.max_mode);
        for (id, value) in &wire.parameters {
            requested.message(3, |parameter| {
                parameter.string(1, id).string(2, value);
            });
        }
    });
    let mut client = Enc::new();
    client.bytes_always(1, &run.finish());
    Built { message: client.finish(), state }
}

/// The history fields rebuilt over the cached side fields (todos, file
/// states, summaries, ...), which survive only while the system prompt is
/// unchanged.
fn conversation_state(cached: Option<&[u8]>, system_ids: &[Vec<u8>], root: &[Vec<u8>], turns: &[Vec<u8>]) -> Vec<u8> {
    let mut state = Enc::new();
    for id in root {
        state.bytes_always(1, id);
    }
    if let Some(cached) = cached.and_then(|bytes| Msg::decode(bytes).ok()) {
        let head = cached.all_bytes(1);
        let same_prompt =
            head.len() >= system_ids.len() && system_ids.iter().zip(&head).all(|(id, cached)| id.as_slice() == *cached);
        if same_prompt {
            for (field, value) in &cached.fields {
                if *field != 1 && *field != 8 {
                    state.raw_field(*field, value);
                }
            }
        }
    }
    for id in turns {
        state.bytes_always(8, id);
    }
    state.finish()
}

fn write_user_message(message: &mut Enc, content: &[Content], message_id: &str) {
    let text = content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    write_user_message_with_text(message, content, &text, message_id);
}

/// A UUID-shaped SHA-256 of `seed`.
fn deterministic_uuid(seed: &str) -> String {
    let digest = hex(&Sha256::digest(seed.as_bytes()));
    format!("{}-{}-{}-{}-{}", &digest[..8], &digest[8..12], &digest[12..16], &digest[16..20], &digest[20..32])
}

/// The content key of a user message's array content.
fn user_content_key(content: &[Content]) -> String {
    let mut hash = Sha256::new();
    for block in content {
        match block {
            Content::Text { text, .. } => {
                hash.update(b"text");
                hash.update(text.as_bytes());
            }
            Content::Image { data, mime_type } => {
                hash.update(b"image");
                hash.update(mime_type.as_bytes());
                hash.update(data.as_bytes());
            }
            _ => {}
        }
    }
    hex(&hash.finalize())
}

fn user_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn has_images(content: &[Content]) -> bool {
    content.iter().any(|block| matches!(block, Content::Image { .. }))
}

/// Kimi K3 is the family whose same-model reasoning Cursor replays from
/// content.
fn replays_thinking(model: &Model, assistant: &crate::types::AssistantMessage) -> bool {
    let id = model.id.to_ascii_lowercase();
    let k3 = id.contains("kimi-k3") || id == "k3" || id.ends_with("/k3");
    k3 && assistant.api == model.api && assistant.provider == model.provider && assistant.model == model.id
}

fn result_text(result: &ToolResultMessage) -> String {
    result
        .content
        .iter()
        .map(|block| match block {
            Content::Text { text, .. } => text.clone(),
            Content::Image { mime_type, .. } => format!("[{mime_type} image]"),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn orphan_result_text(result: &ToolResultMessage) -> String {
    let text = result_text(result);
    format!(
        "{}\n{}",
        if result.is_error { "[Tool Error]" } else { "[Tool Result]" },
        if text.is_empty() { "(empty result)" } else { &text }
    )
}

/// Arguments as Cursor accepts them: JSON values only (non-finite numbers
/// become `null`).
fn normalize_arguments(arguments: &Json) -> serde_json::Map<String, Json> {
    match arguments {
        Json::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    }
}

/// One model round of an assistant message: text, reasoning and the calls
/// issued together.
struct Step {
    content: Vec<Json>,
    call_ids: Vec<String>,
}

fn assistant_steps(model: &Model, assistant: &crate::types::AssistantMessage) -> Vec<Step> {
    let replay_thinking = replays_thinking(model, assistant);
    let mut steps = Vec::new();
    let mut step = Step { content: Vec::new(), call_ids: Vec::new() };
    let mut issued = std::collections::HashSet::new();
    for block in &assistant.content {
        if let Content::ToolCall { id, .. } = block
            && !issued.insert(id.clone())
        {
            continue;
        }
        if !matches!(block, Content::ToolCall { .. }) && !step.call_ids.is_empty() {
            steps.push(std::mem::replace(&mut step, Step { content: Vec::new(), call_ids: Vec::new() }));
        }
        match block {
            Content::Text { text, .. } if !text.is_empty() => step.content.push(json!({"type": "text", "text": text})),
            Content::Thinking { thinking, thinking_signature } if replay_thinking && !thinking.is_empty() => {
                let mut part = json!({
                    "type": "reasoning",
                    "text": thinking,
                    "providerOptions": {"cursor": {"modelName": &*assistant.model}},
                });
                if let Some(signature) = thinking_signature {
                    part["signature"] = Json::String(signature.clone());
                }
                step.content.push(part);
            }
            Content::ToolCall { id, name, arguments, .. } => {
                step.content.push(json!({
                    "type": "tool-call",
                    "toolCallId": normalize_call_id(id),
                    "toolName": name,
                    "args": Json::Object(normalize_arguments(arguments)),
                }));
                step.call_ids.push(id.clone());
            }
            _ => {}
        }
    }
    steps.push(step);
    steps.retain(|step| !step.content.is_empty());
    steps
}

fn root_prompt_messages(
    history: &[Message],
    system_ids: &[Vec<u8>],
    blobs: &mut Blobs,
    model: &Model,
    tool_results: &HashMap<&str, &ToolResultMessage>,
    paired: &std::collections::HashSet<&str>,
) -> Vec<Vec<u8>> {
    let mut entries: Vec<Vec<u8>> = system_ids.to_vec();
    let mut emitted: std::collections::HashSet<String> = std::collections::HashSet::new();
    let push = |blobs: &mut Blobs, entries: &mut Vec<Vec<u8>>, value: Json| {
        entries.push(store_blob(blobs, value.to_string().into_bytes()));
    };
    let tool_entry = |result: &ToolResultMessage| {
        let id = normalize_call_id(&result.tool_call_id);
        let mut part = json!({
            "type": "tool-result",
            "toolName": result.tool_name,
            "toolCallId": id,
            "result": result_text(result),
        });
        if result.is_error {
            part["isError"] = Json::Bool(true);
        }
        json!({"role": "tool", "id": id, "content": [part]})
    };

    for (index, message) in history.iter().enumerate() {
        match message {
            Message::User(user) => {
                let content: Vec<Json> = user
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => {
                            Some(json!({"type": "text", "text": text.trim()}))
                        }
                        Content::Image { data, mime_type } => Some(json!({
                            "type": "image",
                            "image": format!("data:{mime_type};base64,{data}"),
                            "mediaType": mime_type,
                        })),
                        _ => None,
                    })
                    .collect();
                if !content.is_empty() {
                    push(blobs, &mut entries, json!({"role": "user", "content": content}));
                }
            }
            Message::Assistant(assistant) => {
                let steps = assistant_steps(model, assistant);
                let last = steps.len().saturating_sub(1);
                for (step_index, step) in steps.iter().enumerate() {
                    push(blobs, &mut entries, json!({"role": "assistant", "content": step.content}));
                    // The final step's results stay in message order below.
                    if step_index == last {
                        continue;
                    }
                    // This round's results in the order they arrived.
                    for later in &history[index + 1..] {
                        let Message::ToolResult(result) = later else { continue };
                        if !step.call_ids.contains(&result.tool_call_id) || emitted.contains(&result.tool_call_id) {
                            continue;
                        }
                        if let Some(result) = tool_results.get(result.tool_call_id.as_str()) {
                            push(blobs, &mut entries, tool_entry(result));
                            emitted.insert(result.tool_call_id.clone());
                        }
                    }
                }
            }
            Message::ToolResult(result) => {
                if emitted.contains(&result.tool_call_id) {
                    continue;
                }
                if !paired.contains(result.tool_call_id.as_str()) {
                    push(
                        blobs,
                        &mut entries,
                        json!({"role": "assistant", "content": [{"type": "text", "text": orphan_result_text(result)}]}),
                    );
                    continue;
                }
                // A re-dispatched call recorded two results in one batch; the
                // re-run's answer is the one the model saw.
                let mut chosen = result;
                for later in &history[index + 1..] {
                    match later {
                        Message::ToolResult(later) if later.tool_call_id == result.tool_call_id => chosen = later,
                        Message::ToolResult(_) => {}
                        _ => break,
                    }
                }
                push(blobs, &mut entries, tool_entry(chosen));
                emitted.insert(result.tool_call_id.clone());
            }
        }
    }
    entries
}

/// `ConversationStep { toolCall { mcpToolCall { args, result } } }`.
fn tool_call_step(id: &str, name: &str, arguments: &Json, result: Option<&ToolResultMessage>) -> Vec<u8> {
    let call_id = normalize_call_id(id);
    let mut step = Enc::new();
    step.message(2, |tool_call| {
        tool_call.message(15, |mcp| {
            mcp.message(1, |args| {
                args.string(1, name);
                for (key, value) in normalize_arguments(arguments) {
                    args.map_entry(2, &key, &encode_json_value(&value));
                }
                args.string(3, &call_id).string(4, PROVIDER_IDENTIFIER).string(5, name);
            });
            if let Some(result) = result {
                mcp.message(2, |outcome| write_tool_result(outcome, result));
            }
        });
        tool_call.string_always(57, &call_id);
    });
    step.finish()
}

/// `McpToolResult`: success with the content items, or the error text.
fn write_tool_result(outcome: &mut Enc, result: &ToolResultMessage) {
    if result.is_error {
        outcome.message(2, |error| {
            error.string(1, &result_text(result));
        });
        return;
    }
    outcome.message(1, |success| write_content_items(success, &result.content));
}

/// `McpSuccess.content` items from a tool result's blocks.
pub(crate) fn write_content_items(success: &mut Enc, content: &[Content]) {
    for block in content {
        match block {
            Content::Text { text, .. } => {
                success.message(1, |item| {
                    item.message(1, |text_content| {
                        text_content.string(1, text);
                    });
                });
            }
            Content::Image { data, mime_type } => {
                let bytes = STANDARD.decode(data).unwrap_or_default();
                success.message(1, |item| {
                    item.message(2, |image| {
                        image.bytes(1, &bytes).string(2, mime_type);
                    });
                });
            }
            _ => {}
        }
    }
}

fn conversation_turns(
    history: &[Message],
    blobs: &mut Blobs,
    model: &Model,
    tool_results: &HashMap<&str, &ToolResultMessage>,
    paired: &std::collections::HashSet<&str>,
) -> Vec<Vec<u8>> {
    let mut turns = Vec::new();
    let mut index = 0;
    while index < history.len() {
        let Message::User(user) = &history[index] else {
            index += 1;
            continue;
        };
        let text = user_text(&user.content);
        if text.is_empty() && !has_images(&user.content) {
            index += 1;
            continue;
        }
        let message_id = deterministic_uuid(&format!("u:{}:{}", turns.len(), user_content_key(&user.content)));
        let mut user_message = Enc::new();
        write_user_message_with_text(&mut user_message, &user.content, &text, &message_id);
        let user_blob = store_blob(blobs, user_message.finish());
        let mut steps: Vec<Vec<u8>> = Vec::new();
        index += 1;
        while index < history.len() && !matches!(history[index], Message::User(_)) {
            match &history[index] {
                Message::Assistant(assistant) => {
                    let mut issued = std::collections::HashSet::new();
                    for block in &assistant.content {
                        let step = match block {
                            Content::Text { text, .. } if !text.is_empty() => {
                                let mut step = Enc::new();
                                step.message(1, |message| {
                                    message.string(1, text);
                                });
                                step.finish()
                            }
                            Content::Thinking { thinking, .. }
                                if !thinking.is_empty() && replays_thinking(model, assistant) =>
                            {
                                let mut step = Enc::new();
                                step.message(3, |message| {
                                    message.string(1, thinking);
                                });
                                step.finish()
                            }
                            Content::ToolCall { id, name, arguments, .. } => {
                                if !issued.insert(id.clone()) {
                                    continue;
                                }
                                tool_call_step(id, name, arguments, tool_results.get(id.as_str()).copied())
                            }
                            _ => continue,
                        };
                        steps.push(store_blob(blobs, step));
                    }
                }
                Message::ToolResult(result) if !paired.contains(result.tool_call_id.as_str()) => {
                    let mut step = Enc::new();
                    step.message(1, |message| {
                        message.string(1, &orphan_result_text(result));
                    });
                    steps.push(store_blob(blobs, step.finish()));
                }
                _ => {}
            }
            index += 1;
        }
        let mut agent_turn = Enc::new();
        agent_turn.bytes_always(1, &user_blob);
        for step in &steps {
            agent_turn.bytes_always(2, step);
        }
        let mut turn = Enc::new();
        turn.bytes_always(1, &agent_turn.finish());
        turns.push(store_blob(blobs, turn.finish()));
    }
    turns
}

fn write_user_message_with_text(message: &mut Enc, content: &[Content], text: &str, message_id: &str) {
    message.string(1, text).string(2, message_id);
    let images: Vec<(&str, &str)> = content
        .iter()
        .filter_map(|block| match block {
            Content::Image { data, mime_type } => Some((data.as_str(), mime_type.as_str())),
            _ => None,
        })
        .collect();
    if !images.is_empty() {
        message.message(3, |selected| {
            for (data, mime_type) in images {
                let bytes = STANDARD.decode(data).unwrap_or_default();
                selected.message(1, |image| {
                    image.string(2, &uuid_v4()).string(7, mime_type).bytes_always(8, &bytes);
                });
            }
        });
    }
}

// ----- request context -------------------------------------------------------

/// The `RequestContext` Cursor asks for over the exec channel: the system
/// prompts as global user rules, and every tool as an MCP tool (an
/// external-executor run drives no tool natively). `project_schemas`
/// strips composition keywords for models that refuse them.
pub(crate) fn request_context(ctx: &Context, project_schemas: bool) -> Vec<u8> {
    let mut context = Enc::new();
    for (index, content) in system_prompts(ctx).into_iter().enumerate() {
        context.message(2, |rule| {
            rule.string(1, &format!("/dove/system-prompt/{index}.mdc")).string(2, content);
            rule.message(3, |kind| {
                kind.message(1, |_| {});
            });
            // CursorRuleSource.USER
            rule.uint(4, 2);
        });
    }
    for tool in &ctx.tools {
        context.message(7, |definition| write_tool_definition(definition, tool, project_schemas));
    }
    context.finish()
}

/// Cursor serves Claude Fable's tool catalog only without composition
/// keywords (`requires-cursor-tool-schema-projection` on the Fable family in
/// the catalog's `providers/cursor.kdl`).
pub(crate) fn requires_schema_projection(model: &Model) -> bool {
    model.id.to_ascii_lowercase().contains("fable")
}

fn write_tool_definition(definition: &mut Enc, tool: &ToolSpec, project: bool) {
    let schema = match &tool.parameters {
        Json::Object(_) if project => project_schema(&tool.parameters),
        Json::Object(_) => tool.parameters.clone(),
        _ => json!({"type": "object", "properties": {}, "required": []}),
    };
    definition
        .string(1, &tool.name)
        .string(2, &tool.description)
        .bytes_always(3, &encode_json_value(&schema))
        .string(4, PROVIDER_IDENTIFIER)
        .string(5, &tool.name);
}

const COMBINERS: [&str; 3] = ["allOf", "anyOf", "oneOf"];
/// Keys whose value is one subschema, or a list or map of them.
const SUBSCHEMA_KEYS: [&str; 5] = ["items", "additionalProperties", "not", "contains", "propertyNames"];
const SUBSCHEMA_LIST_KEYS: [&str; 1] = ["prefixItems"];
const SUBSCHEMA_MAP_KEYS: [&str; 4] = ["properties", "patternProperties", "$defs", "definitions"];

/// Remove `allOf`/`anyOf`/`oneOf` everywhere while only ever widening what
/// the schema accepts, so every argument the
/// tool's real schema takes is still allowed. Object variants merge into
/// the node (a property only some variants declare becomes unconstrained;
/// only properties every variant requires stay required); any other
/// combiner is dropped. A `not` holding a combiner is dropped whole.
pub(crate) fn project_schema(schema: &Json) -> Json {
    let Json::Object(node) = schema else { return schema.clone() };
    let mut out = serde_json::Map::new();
    for (key, value) in node {
        if key == "not" && contains_combiner(value) {
            continue;
        }
        let projected = if SUBSCHEMA_KEYS.contains(&key.as_str()) || COMBINERS.contains(&key.as_str()) {
            match value {
                Json::Array(items) => Json::Array(items.iter().map(project_schema).collect()),
                other => project_schema(other),
            }
        } else if SUBSCHEMA_LIST_KEYS.contains(&key.as_str()) {
            match value {
                Json::Array(items) => Json::Array(items.iter().map(project_schema).collect()),
                other => other.clone(),
            }
        } else if SUBSCHEMA_MAP_KEYS.contains(&key.as_str()) {
            match value {
                Json::Object(map) => Json::Object(map.iter().map(|(name, item)| (name.clone(), project_schema(item))).collect()),
                other => other.clone(),
            }
        } else {
            value.clone()
        };
        out.insert(key.clone(), projected);
    }
    for combiner in COMBINERS {
        let Some(Json::Array(variants)) = out.remove(combiner) else { continue };
        let objects: Vec<&serde_json::Map<String, Json>> = variants.iter().filter_map(Json::as_object).collect();
        let object_like = objects.len() == variants.len()
            && objects.iter().all(|variant| {
                variant.get("type").is_none_or(|kind| kind == "object") && variant.contains_key("properties")
            });
        if !object_like {
            continue;
        }
        merge_object_variants(&mut out, &objects, combiner == "allOf");
    }
    Json::Object(out)
}

fn contains_combiner(value: &Json) -> bool {
    match value {
        Json::Object(map) => map.iter().any(|(key, item)| COMBINERS.contains(&key.as_str()) || contains_combiner(item)),
        Json::Array(items) => items.iter().any(contains_combiner),
        _ => false,
    }
}

fn merge_object_variants(node: &mut serde_json::Map<String, Json>, variants: &[&serde_json::Map<String, Json>], all: bool) {
    let mut properties = node.get("properties").and_then(Json::as_object).cloned().unwrap_or_default();
    let own: std::collections::HashSet<String> = properties.keys().cloned().collect();
    let names: Vec<String> = variants
        .iter()
        .filter_map(|variant| variant.get("properties").and_then(Json::as_object))
        .flat_map(|map| map.keys().cloned())
        .collect();
    for name in names {
        if own.contains(&name) || properties.contains_key(&name) && !all {
            continue;
        }
        let mut widened: Option<Json> = None;
        for variant in variants {
            let constraint = match variant.get("properties").and_then(|map| map.get(&name)) {
                Some(schema) => schema.clone(),
                None if all => continue,
                None => match variant.get("additionalProperties") {
                    Some(Json::Bool(false)) => continue,
                    Some(extra @ Json::Object(_)) => extra.clone(),
                    _ => json!({}),
                },
            };
            widened = Some(match widened {
                None => constraint,
                Some(existing) if existing == constraint => existing,
                // Variants disagree: anything either allows.
                Some(_) if !all => json!({}),
                Some(existing) => existing,
            });
        }
        properties.insert(name, widened.unwrap_or_else(|| json!({})));
    }
    let required = |map: &serde_json::Map<String, Json>| -> Vec<String> {
        map.get("required").and_then(Json::as_array).map(|names| names.iter().filter_map(|name| name.as_str().map(str::to_owned)).collect()).unwrap_or_default()
    };
    let mut required_names = required(node);
    let from_variants: Vec<String> = if all {
        variants.iter().flat_map(|variant| required(variant)).collect()
    } else {
        // Only what every variant requires stays required.
        let mut common = variants.first().map(|variant| required(variant)).unwrap_or_default();
        for variant in &variants[1.min(variants.len())..] {
            let names = required(variant);
            common.retain(|name| names.contains(name));
        }
        common
    };
    for name in from_variants {
        if !required_names.contains(&name) {
            required_names.push(name);
        }
    }
    node.insert("type".into(), json!("object"));
    node.insert("properties".into(), Json::Object(properties));
    if !required_names.is_empty() {
        node.insert("required".into(), json!(required_names));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        providers::{
            cursor::proto::decode_json_value,
            test_support::{model, user},
        },
        types::{Api, AssistantMessage, StopReason, Usage},
    };

    fn wire(id: &str) -> WireModel {
        WireModel { model_id: id.into(), details_id: id.into(), parameters: Vec::new(), max_mode: false }
    }

    fn blob_json(blobs: &Blobs, id: &[u8]) -> Json {
        serde_json::from_slice(&blobs[id]).unwrap()
    }

    fn decode_run(message: &[u8]) -> Msg<'_> {
        Msg::decode(message).unwrap().msg(1).unwrap()
    }

    fn assistant(content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: Api::CursorAgent,
            provider: Arc::from("cursor"),
            model: Arc::from("composer-2.5"),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 2,
        })
    }

    fn result(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: text.into(), text_signature: None }],
            is_error: false,
            timestamp: 3,
        })
    }

    #[test]
    fn a_first_prompt_is_a_user_action_over_the_system_prompt() {
        let model = model(Api::CursorAgent, "cursor", "composer-2.5", "");
        let ctx = Context { system: vec!["Be brief.".into(), "  ".into()], messages: vec![user("hi")], tools: Vec::new() };
        let mut blobs = Blobs::new();
        let built = build(&model, &ctx, &ctx.messages, "conv-1", &mut blobs, None, &wire("composer-2.5"));
        let run = decode_run(&built.message);
        assert_eq!(run.string(5), "conv-1");
        let state = run.msg(1).unwrap();
        let root = state.all_bytes(1);
        assert_eq!(root.len(), 1, "no history: no rules entry");
        assert_eq!(blob_json(&blobs, root[0]), json!({"role": "system", "content": "Be brief."}));
        assert!(state.all_bytes(8).is_empty());
        let action = run.msg(2).unwrap().msg(1).expect("userMessageAction");
        let message = action.msg(1).unwrap();
        assert_eq!(message.string(1), "hi");
        assert_eq!(message.string(2).len(), 36);
        let details = run.msg(3).unwrap();
        assert_eq!(details.string(1), "composer-2.5");
        assert_eq!(run.msg(9).unwrap().string(1), "composer-2.5");
    }

    #[test]
    fn trailing_tool_results_resume_with_the_calls_and_results_in_history() {
        let model = model(Api::CursorAgent, "cursor", "composer-2.5", "");
        let messages = vec![
            user("read it"),
            assistant(vec![
                Content::Text { text: "Reading.".into(), text_signature: None },
                Content::ToolCall {
                    id: "call|1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "a.rs"}),
                    thought_signature: None,
                },
            ]),
            result("call|1", "fn main() {}"),
        ];
        let ctx = Context { system: vec!["sys".into()], messages: messages.clone(), tools: Vec::new() };
        let mut blobs = Blobs::new();
        let built = build(&model, &ctx, &messages, "conv", &mut blobs, None, &wire("composer-2.5"));
        let run = decode_run(&built.message);
        assert!(run.msg(2).unwrap().has(2), "resumeAction");
        let state = run.msg(1).unwrap();
        let root: Vec<Json> = state.all_bytes(1).into_iter().map(|id| blob_json(&blobs, id)).collect();
        assert_eq!(root[1], json!({"role": "user", "content": "<rules>\nsys\n</rules>"}));
        assert_eq!(root[2], json!({"role": "user", "content": [{"type": "text", "text": "read it"}]}));
        assert_eq!(
            root[3],
            json!({"role": "assistant", "content": [
                {"type": "text", "text": "Reading."},
                {"type": "tool-call", "toolCallId": "call_1", "toolName": "read", "args": {"path": "a.rs"}},
            ]})
        );
        assert_eq!(
            root[4],
            json!({"role": "tool", "id": "call_1", "content": [
                {"type": "tool-result", "toolName": "read", "toolCallId": "call_1", "result": "fn main() {}"},
            ]})
        );
        // The turn: the user message plus a text step and the MCP call with its result.
        let turns = state.all_bytes(8);
        assert_eq!(turns.len(), 1);
        let turn = Msg::decode(&blobs[turns[0]]).unwrap().msg(1).unwrap();
        let user_message = Msg::decode(&blobs[turn.bytes(1).unwrap()]).unwrap();
        assert_eq!(user_message.string(1), "read it");
        let steps = turn.all_bytes(2);
        assert_eq!(steps.len(), 2);
        let call = Msg::decode(&blobs[steps[1]]).unwrap().msg(2).unwrap();
        assert_eq!(call.string(57), "call_1");
        let mcp = call.msg(15).unwrap();
        let args = mcp.msg(1).unwrap();
        assert_eq!(args.string(5), "read");
        let (key, value) = &args.bytes_map(2)[0];
        assert_eq!((key.as_str(), decode_json_value(value).unwrap()), ("path", json!("a.rs")));
        let success = mcp.msg(2).unwrap().msg(1).unwrap();
        assert_eq!(success.msg(1).unwrap().msg(1).unwrap().string(1), "fn main() {}");
    }

    #[test]
    fn cached_side_fields_survive_only_with_the_same_system_prompt() {
        let model = model(Api::CursorAgent, "cursor", "composer-2.5", "");
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("hi")], tools: Vec::new() };
        let mut blobs = Blobs::new();
        let first = build(&model, &ctx, &ctx.messages, "c", &mut blobs, None, &wire("x"));
        // A checkpoint with a todo blob (field 3) and the same system head.
        let mut checkpoint = Enc::new();
        for (field, value) in &Msg::decode(&first.state).unwrap().fields {
            checkpoint.raw_field(*field, value);
        }
        checkpoint.bytes_always(3, b"todo");
        let checkpoint = checkpoint.finish();
        let again = build(&model, &ctx, &ctx.messages, "c", &mut blobs, Some(&checkpoint), &wire("x"));
        assert_eq!(Msg::decode(&again.state).unwrap().all_bytes(3), vec![&b"todo"[..]]);
        let changed = Context { system: vec!["other".into()], ..ctx };
        let fresh = build(&model, &changed, &changed.messages, "c", &mut blobs, Some(&checkpoint), &wire("x"));
        assert!(Msg::decode(&fresh.state).unwrap().all_bytes(3).is_empty());
    }

    #[test]
    fn request_context_carries_rules_and_mcp_tools() {
        let ctx = Context {
            system: vec!["Rule one".into()],
            messages: Vec::new(),
            tools: vec![ToolSpec {
                name: "bash".into(),
                description: "Run a command".into(),
                parameters: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
                strict: false,
            }],
        };
        let bytes = request_context(&ctx, false);
        let context = Msg::decode(&bytes).unwrap();
        let rule = context.msg(2).unwrap();
        assert_eq!(rule.string(2), "Rule one");
        assert!(rule.msg(3).unwrap().has(1), "global rule");
        assert_eq!(rule.uint(4), 2);
        let tool = context.msg(7).unwrap();
        assert_eq!((tool.string(1), tool.string(4), tool.string(5)), ("bash".into(), "dove".into(), "bash".into()));
        assert_eq!(decode_json_value(tool.bytes(3).unwrap()).unwrap()["properties"]["command"]["type"], "string");
    }

    #[test]
    fn fable_schemas_lose_combiners_but_never_narrow() {
        let schema = json!({
            "type": "object",
            "properties": {
                "limit": {"anyOf": [{"type": "integer"}, {"type": "null"}], "description": "Max rows"},
                "target": {"oneOf": [
                    {"type": "object", "properties": {"path": {"type": "string"}, "line": {"type": "integer"}}, "required": ["path", "line"]},
                    {"type": "object", "properties": {"path": {"type": "string"}, "url": {"type": "string"}}, "required": ["path"]},
                ]},
                "mode": {"type": "string", "not": {"anyOf": [{"const": "a"}, {"const": "b"}]}},
            },
            "allOf": [{"type": "object", "properties": {"extra": {"type": "boolean"}}, "required": ["extra"]}],
        });
        let projected = project_schema(&schema);
        assert!(!projected.to_string().contains("anyOf") && !projected.to_string().contains("oneOf"));
        assert!(!projected.to_string().contains("allOf"));
        assert_eq!(projected["properties"]["limit"], json!({"description": "Max rows"}), "a scalar union is dropped, not narrowed");
        let target = &projected["properties"]["target"];
        assert_eq!(target["properties"]["path"], json!({"type": "string"}));
        assert_eq!(target["properties"]["line"], json!({}), "only one variant constrains it");
        assert_eq!(target["required"], json!(["path"]), "only what both variants require");
        assert_eq!(projected["properties"]["mode"], json!({"type": "string"}), "a negated combiner goes whole");
        assert_eq!(projected["properties"]["extra"], json!({"type": "boolean"}));
        assert_eq!(projected["required"], json!(["extra"]));

        let fable = model(Api::CursorAgent, "cursor", "claude-fable-5-high", "");
        assert!(requires_schema_projection(&fable));
        assert!(!requires_schema_projection(&model(Api::CursorAgent, "cursor", "claude-opus-5-high", "")));
    }

    #[test]
    fn steps_split_at_text_after_calls() {
        let model = model(Api::CursorAgent, "cursor", "composer-2.5", "");
        let message = AssistantMessage {
            content: vec![
                Content::ToolCall { id: "a".into(), name: "x".into(), arguments: json!({}), thought_signature: None },
                Content::ToolCall { id: "a".into(), name: "x".into(), arguments: json!({}), thought_signature: None },
                Content::Text { text: "after".into(), text_signature: None },
            ],
            api: Api::CursorAgent,
            provider: Arc::from("cursor"),
            model: Arc::from("composer-2.5"),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            response_id: None,
            timestamp: 0,
        };
        let steps = assistant_steps(&model, &message);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].call_ids, vec!["a".to_owned()], "a repeated call id is issued once");
    }
}
