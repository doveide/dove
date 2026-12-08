//! The shared contract every provider, the catalog, auth and the agent loop
//! compile against.
//!
//! The serde shape of [`Message`] and [`Content`] is dove's stored session
//! JSON: camelCase fields, `"role"`/`"type"` tags and the API identifiers
//! below (`"anthropic-messages"`, `"openai-completions"`, ...).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};

pub type Json = serde_json::Value;

/// A wire protocol. One [`crate::Provider`] implements each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Api {
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "openai-codex-responses")]
    OpenAiCodexResponses,
    /// Chat Completions and every OpenAI-compatible gateway.
    #[serde(rename = "openai-completions")]
    OpenAiChat,
    #[serde(rename = "google-generative-ai")]
    GoogleGenerativeAi,
    /// Factory Droid's LLM proxy, which routes each model to one of the
    /// wires above (`providers::factory_droid`).
    #[serde(rename = "factory-droid-agent")]
    FactoryDroidAgent,
    /// Google Cloud Code Assist (`cloudcode-pa.googleapis.com/v1internal`):
    /// Gemini CLI and Antigravity logins.
    #[serde(rename = "google-gemini-cli")]
    GoogleGeminiCli,
    /// Vertex AI `streamGenerateContent` (API key or Application Default
    /// Credentials).
    #[serde(rename = "google-vertex")]
    GoogleVertex,
    /// Amazon Bedrock Converse (`/model/{id}/converse-stream`, SigV4 or a
    /// Bedrock API key).
    #[serde(rename = "bedrock-converse-stream")]
    BedrockConverseStream,
    /// Azure OpenAI `/responses` (`api-key` header, `api-version` query).
    #[serde(rename = "azure-openai-responses")]
    AzureOpenAiResponses,
    /// GitLab Duo Agent Platform's workflow WebSocket.
    #[serde(rename = "gitlab-duo-agent")]
    GitlabDuoAgent,
    /// Cursor's Connect-RPC agent protocol.
    #[serde(rename = "cursor-agent")]
    CursorAgent,
    /// Devin's Cascade chat (Codeium/Windsurf API server, Connect-RPC).
    #[serde(rename = "devin-agent")]
    DevinAgent,
}

/// Reasoning effort, lowest first. "Off" is the absence of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum Message {
    User(UserMessage),
    Assistant(AssistantMessage),
    ToolResult(ToolResultMessage),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    pub content: Vec<Content>,
    /// Unix milliseconds.
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub content: Vec<Content>,
    pub api: Api,
    pub provider: Arc<str>,
    pub model: Arc<str>,
    pub usage: Usage,
    pub stop_reason: StopReason,
    /// Set when `stop_reason` is `Error` or `Aborted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    /// Unix milliseconds.
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: Vec<Content>,
    pub is_error: bool,
    /// Unix milliseconds.
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Content {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_signature: Option<String>,
    },
    Thinking {
        thinking: String,
        /// Replayed unmodified (Anthropic signature, OpenAI encrypted reasoning item).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    Image {
        /// Base64.
        data: String,
        mime_type: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Json,
        /// Gemini thought signature, or Chat Completions `reasoning_details`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
}

/// A tool as the model sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Json,
    pub strict: bool,
}

/// Tokens of one assistant message. `input` excludes cached tokens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// All cache writes, 5-minute and 1-hour.
    pub cache_write: u64,
    /// The 1-hour part of `cache_write`.
    #[serde(default)]
    pub cache_write_1h: u64,
    /// Reasoning tokens, a subset of `output`, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    #[serde(default)]
    pub cost: Cost,
    /// The provider never reported these tokens (the reply was cut short):
    /// they are estimated from the request and what streamed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
}

/// USD.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
}

/// One model of one provider; identity is `provider/id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub provider: Arc<str>,
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub api: Api,
    pub base_url: Arc<str>,
    pub context_window: u32,
    pub max_tokens: u32,
    /// Accepts image input.
    pub images: bool,
    /// `None`: no reasoning control.
    pub thinking: Option<ThinkingSpec>,
    pub pricing: Pricing,
    pub compat: Compat,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingSpec {
    pub mode: ThinkingMode,
    /// The efforts this model accepts, lowest first.
    pub efforts: Vec<Effort>,
    /// Token budget per [`Effort`] (indexed by its order) for budget modes;
    /// `None` uses the defaults.
    pub budgets: Option<[u32; 6]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingMode {
    /// An effort string (OpenAI `reasoning.effort`).
    Effort,
    /// A token budget (Anthropic `budget_tokens`, Gemini 2.x `thinkingBudget`).
    Budget,
    /// Gemini 3 `thinkingLevel`.
    GoogleLevel,
    /// Anthropic `{type:"adaptive"}` plus `output_config.effort`.
    AnthropicAdaptive,
}

/// USD per 1M tokens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// Chat Completions compatibility flags.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compat {
    pub max_tokens_field: MaxTokensField,
    pub developer_role: bool,
    pub reasoning_effort: bool,
    pub usage_in_streaming: bool,
    pub strict_tools: bool,
    /// Tool call ids of exactly 9 alphanumeric characters.
    pub mistral_tool_ids: bool,
    pub reasoning_format: ReasoningFormat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensField {
    #[default]
    MaxCompletionTokens,
    MaxTokens,
}

/// How a Chat Completions request asks for reasoning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReasoningFormat {
    /// `reasoning_effort: "<effort>"`.
    #[default]
    OpenAi,
    /// `reasoning: {effort}`.
    OpenRouter,
    /// `thinking: {type: "enabled"|"disabled"}`.
    Zai,
    /// `enable_thinking: bool`.
    Qwen,
}

/// A system block that starts with one of these is volatile: it differs
/// from agent to agent, or changes during a session. It and every block
/// after it sit behind the prompt-cache anchors, so what comes before stays
/// shared (`<memories>`, `<project-context>`, Flock's `<agent>`).
pub const VOLATILE_SYSTEM_MARKERS: [&str; 3] = ["<memories>", "<project-context>", "<agent>"];

/// A system block that starts with this is the same for every agent of one
/// project but differs between projects (Flock's `<project>`: rules files,
/// skills, MCP notes).
pub const PROJECT_SYSTEM_MARKER: &str = "<project>";

/// One request: system blocks (the stable ones first, then the volatile
/// ones, see [`VOLATILE_SYSTEM_MARKERS`]), the conversation, and the tools.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    pub system: Vec<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

impl Context {
    /// How many leading system blocks are stable: all before the first
    /// volatile one. Requests that agree on the tools and on these blocks
    /// share a cached prefix.
    pub fn stable_system_len(system: &[String]) -> usize {
        system
            .iter()
            .position(|block| VOLATILE_SYSTEM_MARKERS.iter().any(|marker| block.trim_start().starts_with(marker)))
            .unwrap_or(system.len())
    }

    /// How many leading system blocks every project shares: all before the
    /// first project or volatile block. A provider whose model reads the
    /// tools after the system text sends only these as the system message
    /// (the rest with the first user message), so the tools join the prefix
    /// that requests from any project and run share.
    pub fn shared_system_len(system: &[String]) -> usize {
        system
            .iter()
            .position(|block| {
                let block = block.trim_start();
                block.starts_with(PROJECT_SYSTEM_MARKER) || VOLATILE_SYSTEM_MARKERS.iter().any(|marker| block.starts_with(marker))
            })
            .unwrap_or(system.len())
    }
}

/// Cooperative cancellation, shared by clones. A [`linked`](Self::linked)
/// signal is aborted on its own or with the one it was linked to.
#[derive(Clone, Debug, Default)]
pub struct AbortSignal(Arc<AtomicBool>, Option<Arc<AbortSignal>>);

impl AbortSignal {
    pub fn abort(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.0.load(Ordering::SeqCst) || self.1.as_ref().is_some_and(|parent| parent.is_aborted())
    }

    /// A signal of its own that `self` aborting aborts too (one tool call
    /// of a turn: stopping it leaves the turn going).
    pub fn linked(&self) -> Self {
        Self(Arc::default(), Some(Arc::new(self.clone())))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheRetention {
    None,
    /// The provider default (Anthropic 5 minutes).
    #[default]
    Short,
    /// Anthropic `ttl: "1h"` where supported.
    Long,
}

#[derive(Clone, Debug, Default)]
pub struct StreamOptions {
    pub max_tokens: Option<u32>,
    /// `None`: thinking off.
    pub effort: Option<Effort>,
    pub cache: CacheRetention,
    /// Prompt cache key (OpenAI `prompt_cache_key`) and session headers.
    pub session_id: Option<String>,
    pub temperature: Option<f32>,
    pub abort: AbortSignal,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    TextDelta {
        index: usize,
        delta: String,
    },
    ThinkingDelta {
        index: usize,
        delta: String,
    },
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallDelta {
        index: usize,
        partial_json: String,
    },
    /// Terminal, exactly once. `Error`/`Aborted` carry `error_message`.
    Done(AssistantMessage),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthKind {
    ApiKey,
    OAuth,
    #[default]
    None,
}

/// A credential ready to send.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedAuth {
    pub kind: AuthKind,
    /// API key or access token; empty for [`AuthKind::None`].
    pub token: String,
    /// ChatGPT account id (Codex).
    pub account_id: Option<String>,
    /// Google Cloud project (Gemini CLI).
    pub project_id: Option<String>,
    /// Row in `auth.db`, for [`crate::CredentialSource::report_failure`];
    /// `None` for environment variables.
    pub credential_id: Option<i64>,
    /// This credential's API host, over the model's base URL (Copilot's
    /// per-account endpoint, an Enterprise host, a Factory region).
    pub base_url: Option<String>,
    /// Request headers this credential needs (Kimi's device fingerprint,
    /// Copilot's identity headers).
    pub headers: Vec<(String, String)>,
}

/// What a failed request means for the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    /// 429, 5xx, overloaded, network: back off and retry (§2.7).
    Retryable,
    /// The context doesn't fit: compact, then retry.
    Overflow,
    /// 401/403: refresh or disable the credential.
    Auth,
    /// An image in the request is too large for the provider (a request
    /// with many images allows smaller ones than one with few): make the
    /// conversation's images smaller, then retry. `limit`: the largest
    /// side in pixels, when the provider said.
    ImageTooLarge { limit: Option<u32> },
    /// Anything else: end the turn with `StopReason::Error`.
    Fatal,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn messages_use_the_stored_session_shape() {
        let message = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Text { text: "hi".into(), text_signature: None },
                Content::ToolCall {
                    id: "call_1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "a.rs" }),
                    thought_signature: None,
                },
            ],
            api: Api::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["role"], "assistant");
        assert_eq!(value["api"], "anthropic-messages");
        assert_eq!(value["stopReason"], "toolUse");
        assert_eq!(value["content"][0], json!({ "type": "text", "text": "hi" }));
        assert_eq!(value["content"][1]["type"], "toolCall");
        assert_eq!(value["usage"]["cacheRead"], 0);
        assert_eq!(serde_json::from_value::<Message>(value).unwrap(), message);

        let result = json!({
            "role": "toolResult", "toolCallId": "call_1", "toolName": "read",
            "content": [{ "type": "image", "data": "AA==", "mimeType": "image/png" }],
            "isError": false, "timestamp": 2,
        });
        assert!(matches!(serde_json::from_value::<Message>(result).unwrap(), Message::ToolResult(_)));
        assert_eq!(serde_json::to_value(Effort::XHigh).unwrap(), "xhigh");
    }

    #[test]
    fn abort_is_shared_by_clones() {
        let signal = AbortSignal::default();
        let clone = signal.clone();
        assert!(!clone.is_aborted());
        signal.abort();
        assert!(clone.is_aborted());
    }
}
