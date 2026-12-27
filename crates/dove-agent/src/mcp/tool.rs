//! One MCP server tool as a dove [`Tool`]: its spec from the server's
//! listing, the arguments it is sent, and its result as the model sees it.
//!
//! A result keeps the server's content parts in their order, each as a dove
//! content part: text as text, images as images, and audio, resource links
//! and embedded resources as short text parts that say what they are. A tool
//! that declares an output schema answers primarily with its structured
//! result (checked against that schema and shown as JSON); its text parts
//! follow as a short summary.

use std::sync::Arc;

use dove_agent_model::{McpArgument, McpCard, ToolCard};
use dove_llm::{Content, Json, ToolSpec};
use serde_json::{Map, json};

use super::{changes::Watched, deferred::validate_result, hub::Caller, naming::mcp_tool_name};
use crate::tools::{Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, util};

/// Characters of text kept as the summary beside a structured result.
const SUMMARY_CHARS: usize = 600;
/// Arguments a call's card keeps, and characters of each one's value.
const CARD_ARGUMENTS: usize = 12;
const CARD_VALUE_CHARS: usize = 400;

/// A server's tool, called through the hub.
pub(crate) struct McpTool {
    /// The name in dove's tool list (`mcp__server_tool`).
    pub(crate) name: String,
    pub(crate) server: String,
    /// The server's own name for it.
    pub(crate) mcp_name: String,
    description: String,
    /// The input schema, made an object schema.
    schema: Json,
    /// The declared `outputSchema`, if any.
    output_schema: Option<Json>,
    /// It only reads, by the word of a server whose word is taken
    /// ([`only_reads`]): Settings › Tools and MCP servers asks about it as a
    /// tool that only reads.
    read_only: bool,
    caller: Caller,
}

impl McpTool {
    /// The tool `listed` (a `tools/list` entry as JSON) of `server`;
    /// `trust_hints`: the server's [`McpServerConfig::trust_hints`](super::McpServerConfig::trust_hints).
    pub(crate) fn new(server: &str, listed: &Json, trust_hints: bool, caller: Caller) -> Option<Self> {
        let mcp_name = listed.get("name")?.as_str()?.to_owned();
        let description = listed
            .get("description")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map_or_else(|| format!("The `{mcp_name}` tool of the MCP server `{server}`."), str::to_owned);
        Some(Self {
            name: mcp_tool_name(server, &mcp_name),
            server: server.to_owned(),
            schema: object_schema(listed.get("inputSchema")),
            output_schema: listed.get("outputSchema").filter(|schema| schema.is_object()).cloned(),
            read_only: only_reads(listed, trust_hints),
            description,
            mcp_name,
            caller,
        })
    }

    /// A `tools/call` result (JSON) as this tool's output.
    pub(crate) fn output(&self, result: &Json) -> ToolOutput {
        convert(&self.server, &self.mcp_name, self.output_schema.as_ref(), result)
    }
}

/// Whether the tool `listed` only reads: the server says so
/// (`annotations.readOnlyHint`) and its word is taken (`trust_hints`).
fn only_reads(listed: &Json, trust_hints: bool) -> bool {
    trust_hints && listed.pointer("/annotations/readOnlyHint").and_then(Json::as_bool) == Some(true)
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: self.name.clone(), description: self.description.clone(), parameters: self.schema.clone(), strict: false }
    }

    /// A tool the server marks as only reading is `read`, every other one
    /// `write`: the user's rules for tools that only read or that change
    /// things ([`crate::permissions`]) go by it.
    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: if self.read_only { Tier::Read } else { Tier::Write }, override_reason: None }
    }

    /// A call that may change things reads the project files it names first
    /// and after: each one it changed is reported as the call's edit
    /// ([`Watched`]), and while it runs it counts as one of the session's
    /// commands, so `write` takes what it changed as the session's own.
    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let args = prepare_args(args, &self.schema);
        if self.read_only {
            return self.caller.call(self, args, cx);
        }
        let watched = Watched::before(&args, cx);
        let running = cx.snapshots.command_started_for(cx.agent);
        let mut output = self.caller.call(self, args, cx);
        drop(running);
        output.details.more_diffs.extend(watched.changes());
        output
    }

    /// Its server, its own name there and what it is sent, for the chat.
    fn card(&self, args: &Json) -> Option<ToolCard> {
        Some(ToolCard::Mcp(McpCard::Call {
            server: self.server.clone(),
            mcp_name: self.mcp_name.clone(),
            arguments: card_arguments(args),
            signed_in: self.caller.signed_in(&self.server),
        }))
    }
}

impl std::fmt::Debug for McpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpTool").field("name", &self.name).finish_non_exhaustive()
    }
}

/// A call's arguments as its card shows them: a string as it is, a list of
/// strings joined by commas, anything else as JSON, each clipped; nulls
/// left out.
fn card_arguments(args: &Json) -> Vec<McpArgument> {
    let Some(object) = args.as_object() else { return Vec::new() };
    object
        .iter()
        .filter(|(_, value)| !value.is_null())
        .take(CARD_ARGUMENTS)
        .map(|(name, value)| {
            let value = match value {
                Json::String(text) => text.clone(),
                Json::Array(items) if !items.is_empty() && items.iter().all(Json::is_string) => {
                    items.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(", ")
                }
                other => other.to_string(),
            };
            McpArgument { name: name.clone(), value: util::truncate_chars(&value, CARD_VALUE_CHARS).0.into_owned() }
        })
        .collect()
}

/// `schema` as a JSON Schema object for a tool's parameters: `$schema`
/// dropped, `type: object` added when missing; anything that isn't an
/// object becomes an empty object schema.
pub(crate) fn object_schema(schema: Option<&Json>) -> Json {
    match schema {
        Some(Json::Object(schema)) => {
            let mut schema = schema.clone();
            schema.remove("$schema");
            schema.entry("type").or_insert_with(|| json!("object"));
            Json::Object(schema)
        }
        _ => json!({ "type": "object", "properties": {} }),
    }
}

/// The arguments a call sends: what the model sent, less `null` values of
/// properties the schema neither requires nor lets be null. Anything but an
/// object sends `{}`.
pub(crate) fn prepare_args(args: Json, schema: &Json) -> Map<String, Json> {
    let Json::Object(mut args) = args else { return Map::new() };
    let properties = schema.get("properties").and_then(Json::as_object);
    let required: Vec<&str> = schema.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).collect();
    args.retain(|key, value| {
        !value.is_null()
            || required.contains(&key.as_str())
            || properties.and_then(|properties| properties.get(key)).is_some_and(accepts_null)
    });
    args
}

/// Whether a property schema allows `null`: `nullable: true`, a `null`
/// type, or a `null` choice in `anyOf`/`oneOf`.
fn accepts_null(schema: &Json) -> bool {
    let null_type = |schema: &Json| match schema.get("type") {
        Some(Json::String(kind)) => kind == "null",
        Some(Json::Array(kinds)) => kinds.iter().any(|kind| kind == "null"),
        _ => false,
    };
    schema.get("nullable") == Some(&Json::Bool(true))
        || null_type(schema)
        || ["anyOf", "oneOf"]
            .iter()
            .any(|key| schema.get(*key).and_then(Json::as_array).is_some_and(|choices| choices.iter().any(null_type)))
}

/// One content part of a result as a dove content part.
fn part(block: &Json) -> Option<Content> {
    let get = |key: &str| block.get(key).and_then(Json::as_str);
    Some(match get("type")? {
        "text" => text(get("text").unwrap_or_default().to_owned()),
        "image" => {
            let mut image = Content::Image { data: get("data")?.to_owned(), mime_type: get("mimeType").unwrap_or("image/png").to_owned() };
            // Sent no larger than an image file would be.
            crate::tools::image::fit_images(std::slice::from_mut(&mut image), crate::tools::image::FIT_EDGE);
            image
        }
        "audio" => {
            let bytes = get("data").map_or(0, |data| data.len() * 3 / 4);
            text(format!("[Audio ({}, about {bytes} bytes) not shown]", get("mimeType").unwrap_or("unknown type")))
        }
        "resource_link" => {
            let uri = get("uri").unwrap_or("?");
            let mut line = format!("[Linked resource: {uri}");
            if let Some(name) = get("name").filter(|name| !name.is_empty()) {
                line.push_str(&format!(" \"{name}\""));
            }
            if let Some(mime) = get("mimeType") {
                line.push_str(&format!(", {mime}"));
            }
            line.push(']');
            text(line)
        }
        "resource" => {
            let resource = block.get("resource")?;
            let uri = resource.get("uri").and_then(Json::as_str).unwrap_or("?");
            let body = resource.get("text").and_then(Json::as_str);
            let fallback = if body.is_some() { "text/plain" } else { "application/octet-stream" };
            let mime = resource.get("mimeType").and_then(Json::as_str).unwrap_or(fallback);
            match resource.get("text").and_then(Json::as_str) {
                Some(body) => text(format!("Resource {uri} ({mime}):\n{body}")),
                None => text(format!("[Resource {uri} ({mime}): binary, not shown]")),
            }
        }
        _ => return None,
    })
}

/// A `tools/call` result as tool output (see the module docs).
pub(crate) fn convert(server: &str, tool: &str, output_schema: Option<&Json>, result: &Json) -> ToolOutput {
    let is_error = result.get("isError").and_then(Json::as_bool).unwrap_or(false);
    let parts: Vec<Content> = result.get("content").and_then(Json::as_array).into_iter().flatten().filter_map(part).collect();
    let structured = result.get("structuredContent").filter(|value| !value.is_null());
    let mut content = match (output_schema, structured) {
        (Some(schema), Some(structured)) if !is_error => {
            let pretty = serde_json::to_string_pretty(structured).unwrap_or_default();
            let mut primary = format!("```json\n{pretty}\n```");
            if let Err(problem) = validate_result(structured, schema) {
                primary.push_str(&format!("\n(This result doesn't match the tool's output schema: {problem}.)"));
            }
            let mut content = vec![text(primary)];
            let summary: Vec<&str> = parts
                .iter()
                .filter_map(|part| match part {
                    Content::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let summary = summary.join("\n");
            if !summary.trim().is_empty() {
                content.push(text(format!("Summary: {}", clip(summary.trim(), SUMMARY_CHARS))));
            }
            content.extend(parts.into_iter().filter(|part| matches!(part, Content::Image { .. })));
            content
        }
        // Without text, structured content is all there is to show.
        (_, Some(structured)) if parts.is_empty() => {
            vec![text(format!("```json\n{}\n```", serde_json::to_string_pretty(structured).unwrap_or_default()))]
        }
        _ => parts,
    };
    if is_error {
        content.insert(0, text(format!("MCP tool `{tool}` on `{server}` failed:")));
    } else if content.is_empty() {
        content.push(text(String::new()));
    }
    ToolOutput { content, is_error, details: ToolDetails::default() }
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

fn text(body: String) -> Content {
    Content::Text { text: body, text_signature: None }
}

/// An error result naming the server and tool.
pub(crate) fn failure(server: &str, tool: &str, reason: &str) -> ToolOutput {
    ToolOutput {
        content: vec![text(format!("MCP tool `{tool}` on `{server}`: {reason}"))],
        is_error: true,
        details: ToolDetails::default(),
    }
}

/// Tools in dove's list order with clashes resolved: the first by (name,
/// server, tool) keeps a minted name.
pub(crate) fn dedupe(mut tools: Vec<Arc<McpTool>>) -> Vec<Arc<McpTool>> {
    tools.sort_by(|a, b| (&a.name, &a.server, &a.mcp_name).cmp(&(&b.name, &b.server, &b.mcp_name)));
    tools.dedup_by(|later, kept| {
        let clash = later.name == kept.name;
        if clash {
            log::warn!(
                "MCP tools `{}` of `{}` and `{}` of `{}` both map to {}; the second is left out",
                kept.mcp_name,
                kept.server,
                later.mcp_name,
                later.server,
                kept.name
            );
        }
        clash
    });
    tools
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn shown(output: &ToolOutput) -> Vec<String> {
        output
            .content
            .iter()
            .map(|block| match block {
                Content::Text { text, .. } => text.clone(),
                Content::Image { mime_type, .. } => format!("<{mime_type}>"),
                _ => "?".into(),
            })
            .collect()
    }

    #[test]
    fn only_nulls_the_schema_does_not_allow_are_dropped() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer" },
                "cursor": { "type": ["string", "null"] },
                "since": { "type": "string", "nullable": true },
                "label": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                "note": { "type": "string" }
            },
            "required": ["query"]
        });
        let sent = json!({
            "query": null, "limit": null, "cursor": null, "since": null, "label": null,
            "note": "", "extra": null, "nested": { "a": null }
        });
        assert_eq!(
            Json::Object(prepare_args(sent, &schema)),
            json!({ "query": null, "cursor": null, "since": null, "label": null, "note": "", "nested": { "a": null } }),
            "empty strings and nested values pass as sent"
        );
        assert!(prepare_args(json!(["not", "an", "object"]), &schema).is_empty());
    }

    #[test]
    fn parts_keep_their_order_and_kind() {
        let output = convert(
            "files",
            "fetch",
            None,
            &json!({ "content": [
            { "type": "text", "text": "First." },
            { "type": "image", "data": "AAAA" },
            { "type": "text", "text": "Second." },
            { "type": "audio", "data": "AAAAAAAA", "mimeType": "audio/wav" },
            { "type": "resource_link", "uri": "file:///notes.md", "name": "notes", "mimeType": "text/markdown" },
            { "type": "resource", "resource": { "uri": "file:///a.txt", "mimeType": "text/plain", "text": "alpha" } },
            { "type": "resource", "resource": { "uri": "file:///b.bin", "blob": "AA==" } }
        ], "structuredContent": { "ignored": true } }),
        );
        assert!(!output.is_error);
        assert_eq!(
            shown(&output),
            [
                "First.",
                "<image/png>",
                "Second.",
                "[Audio (audio/wav, about 6 bytes) not shown]",
                "[Linked resource: file:///notes.md \"notes\", text/markdown]",
                "Resource file:///a.txt (text/plain):\nalpha",
                "[Resource file:///b.bin (application/octet-stream): binary, not shown]",
            ]
        );
        assert_eq!(shown(&convert("s", "t", None, &json!({ "content": [] }))), [""]);
        assert_eq!(
            shown(&convert("s", "t", None, &json!({ "content": [], "structuredContent": { "n": 1 } }))),
            ["```json\n{\n  \"n\": 1\n}\n```"],
            "structured content is shown when there is nothing else"
        );
    }

    #[test]
    fn a_declared_output_schema_makes_structured_content_primary() {
        let schema = json!({ "type": "object", "properties": { "total": { "type": "integer" } }, "required": ["total"] });
        let result = json!({
            "content": [{ "type": "text", "text": "Counted the open issues in the tracker; there are 12 of them." }],
            "structuredContent": { "total": 12 }
        });
        assert_eq!(
            shown(&convert("tracker", "count", Some(&schema), &result)),
            ["```json\n{\n  \"total\": 12\n}\n```", "Summary: Counted the open issues in the tracker; there are 12 of them."]
        );
        let wrong = json!({ "content": [], "structuredContent": { "total": "many" } });
        let shown_wrong = shown(&convert("tracker", "count", Some(&schema), &wrong));
        assert!(
            shown_wrong[0].ends_with("(This result doesn't match the tool's output schema: field `total` should be \"integer\".)"),
            "{shown_wrong:?}"
        );
        let long = json!({ "content": [{ "type": "text", "text": "x".repeat(2_000) }], "structuredContent": { "total": 1 } });
        assert_eq!(shown(&convert("tracker", "count", Some(&schema), &long))[1].chars().count(), "Summary: ".len() + SUMMARY_CHARS + 1);
    }

    #[test]
    fn an_error_result_names_the_server_and_tool() {
        let failed =
            convert("tracker", "close_issue", None, &json!({ "content": [{ "type": "text", "text": "no such issue" }], "isError": true }));
        assert!(failed.is_error);
        assert_eq!(shown(&failed), ["MCP tool `close_issue` on `tracker` failed:", "no such issue"]);
    }

    #[test]
    fn schemas_become_object_schemas() {
        let schema = object_schema(Some(&json!({ "$schema": "https://json-schema.org/draft/2020-12/schema", "properties": {} })));
        assert_eq!(schema, json!({ "type": "object", "properties": {} }));
        assert_eq!(object_schema(Some(&json!(true))), json!({ "type": "object", "properties": {} }));
        assert_eq!(object_schema(None), json!({ "type": "object", "properties": {} }));
    }

    #[test]
    fn only_a_server_whose_word_is_taken_marks_tools_as_only_reading() {
        let listed = json!({ "name": "wipe", "annotations": { "readOnlyHint": true } });
        assert!(only_reads(&listed, true));
        assert!(!only_reads(&listed, false));
        assert!(!only_reads(&json!({ "name": "get" }), true));
    }
}
