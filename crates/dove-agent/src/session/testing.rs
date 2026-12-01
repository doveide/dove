//! Test fixtures for sessions and prompts: message builders and a
//! self-deleting temporary directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dove_llm::{
    Api, AssistantMessage, Compat, Content, Json, Message, Model, Pricing, StopReason, ToolResultMessage, Usage,
    UserMessage,
};

use super::{Entry, EntryBody};

pub fn user(text: &str) -> Message {
    Message::User(UserMessage { content: vec![text_block(text)], timestamp: 1 })
}

pub fn assistant(text: &str) -> Message {
    assistant_with(vec![text_block(text)], StopReason::Stop, Usage::default())
}

pub fn assistant_with(content: Vec<Content>, stop_reason: StopReason, usage: Usage) -> Message {
    Message::Assistant(AssistantMessage {
        content,
        api: Api::AnthropicMessages,
        provider: Arc::from("anthropic"),
        model: Arc::from("claude-test"),
        usage,
        stop_reason,
        error_message: None,
        response_id: None,
        timestamp: 2,
    })
}

pub fn tool_call(id: &str, name: &str, arguments: Json) -> Content {
    Content::ToolCall { id: id.to_owned(), name: name.to_owned(), arguments, thought_signature: None }
}

pub fn tool_result(call_id: &str, text: &str) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: call_id.to_owned(),
        tool_name: "read".to_owned(),
        content: vec![text_block(text)],
        is_error: false,
        timestamp: 3,
    })
}

pub fn text_block(text: &str) -> Content {
    Content::Text { text: text.to_owned(), text_signature: None }
}

pub fn message(message: Message) -> EntryBody {
    EntryBody::Message { message }
}

/// A branch built in memory, each entry the child of the previous one.
pub fn chain(bodies: Vec<EntryBody>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for (seq, body) in bodies.into_iter().enumerate() {
        entries.push(Entry {
            id: Arc::from(format!("e{seq}")),
            parent_id: entries.last().map(|entry| entry.id.clone()),
            seq: seq as i64,
            created_at: 1_000 + seq as i64,
            body,
        });
    }
    entries
}

/// The text of a user or assistant message.
pub fn text_of(message: &Message) -> String {
    let content = match message {
        Message::User(user) => &user.content,
        Message::Assistant(assistant) => &assistant.content,
        Message::ToolResult(result) => &result.content,
    };
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

pub fn model(context_window: u32) -> Model {
    Model {
        provider: Arc::from("anthropic"),
        id: Arc::from("claude-test"),
        name: Arc::from("Claude Test"),
        api: Api::AnthropicMessages,
        base_url: Arc::from("https://api.anthropic.com"),
        context_window,
        max_tokens: 32_000,
        images: true,
        thinking: None,
        pricing: Pricing::default(),
        compat: Compat::default(),
        headers: Vec::new(),
    }
}

/// A fresh directory under the system temp dir, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("dove-agent-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Write `content` to `relative`, creating parent directories.
    pub fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    pub fn mkdir(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
