//! The Binary view's client: every Zword tool, called from any thread or
//! executor. A call whose future is dropped is cancelled at the server, so
//! its worker is free for the next one.

use std::{fmt, path::Path, sync::Arc};

use anyhow::{Context, Result, anyhow};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientConfig, ClientRequest, ServerResult},
    service::{PeerRequestOptions, RunningService, ServiceError},
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::{Engine, Tools};

/// Why a call has no reply document.
#[derive(Clone, Debug, PartialEq)]
pub enum CallError {
    /// The tool ran and failed: Zword's failure document, with `status`,
    /// `message` and often `error`, `reason` and `retryable`.
    Failed(Value),
    /// The server refused the request itself (an unknown tool, arguments
    /// that do not fit its schema).
    Rejected(String),
    /// The connection or the engine is gone.
    Disconnected,
    /// The reply was not a tool result holding a JSON document.
    Malformed(String),
}

impl CallError {
    /// One line for the user.
    pub fn message(&self) -> String {
        match self {
            CallError::Failed(document) => document["message"].as_str().map_or_else(|| document.to_string(), str::to_owned),
            CallError::Rejected(message) => message.clone(),
            CallError::Disconnected => "the binary analysis engine is not running".to_owned(),
            CallError::Malformed(message) => format!("the binary analysis engine answered unexpectedly: {message}"),
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for CallError {}

/// A connection with every tool, as Zword's own GUI has. Clones share it;
/// the connection closes with the last.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    service: RunningService<RoleClient, ClientConfig>,
    runtime: tokio::runtime::Handle,
}

fn client_config() -> ClientConfig {
    serde_json::from_value(serde_json::json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {},
        "clientInfo": { "name": "dove", "version": env!("CARGO_PKG_VERSION") }
    }))
    .expect("a valid initialize request")
}

impl Client {
    /// Connect to `engine`'s server for `project` (`None`: the inbox
    /// alone), starting it if none runs.
    pub async fn connect(engine: &Engine, project: Option<&Path>) -> Result<Client> {
        let stream = engine.connect(project, Tools::Full).await?;
        let runtime = engine.handle();
        let service = runtime
            .spawn(async move { client_config().serve(stream).await })
            .await
            .map_err(|error| anyhow!("the binary analysis engine stopped: {error}"))?
            .context("connecting to the binary analysis engine")?;
        Ok(Client { inner: Arc::new(Inner { service, runtime }) })
    }

    /// Call `tool` with `arguments` (a JSON object) and return its reply
    /// document.
    pub async fn call(&self, tool: &str, arguments: Value) -> Result<Value, CallError> {
        let Value::Object(arguments) = arguments else {
            return Err(CallError::Rejected(format!("the arguments of {tool} are not an object")));
        };
        let peer = self.inner.service.peer().clone();
        let request =
            ClientRequest::CallToolRequest(CallToolRequest::new(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments)));
        // Dropped with this future: the call is cancelled.
        let (_cancel, cancelled) = oneshot::channel::<()>();
        let call = self.inner.runtime.spawn(async move {
            let pending = peer.send_request_with_option(request, PeerRequestOptions::no_options()).await.map_err(failure)?;
            let id = pending.id.clone();
            tokio::select! {
                response = pending.await_response() => response.map_err(failure),
                _ = cancelled => {
                    let reason = Some("the Binary view no longer needs it".to_owned());
                    let _ = peer.notify_cancelled(CancelledNotificationParam::new(Some(id), reason)).await;
                    Err(CallError::Disconnected)
                }
            }
        });
        match call.await.map_err(|_| CallError::Disconnected)?? {
            ServerResult::CallToolResult(result) => {
                let reply = serde_json::to_value(&result).map_err(|error| CallError::Malformed(error.to_string()))?;
                document(&reply)
            }
            _ => Err(CallError::Malformed(format!("{tool} did not answer with a tool result"))),
        }
    }
}

fn failure(error: ServiceError) -> CallError {
    match error {
        ServiceError::McpError(error) => CallError::Rejected(error.message.into_owned()),
        ServiceError::TransportClosed | ServiceError::Cancelled { .. } => CallError::Disconnected,
        other => CallError::Malformed(other.to_string()),
    }
}

/// The JSON document of a tool result (`structuredContent`, else its first
/// text block), or the failure it reports.
fn document(reply: &Value) -> Result<Value, CallError> {
    let document = match reply.get("structuredContent").filter(|value| !value.is_null()) {
        Some(structured) => structured.clone(),
        None => {
            let text = reply["content"]
                .as_array()
                .and_then(|blocks| blocks.iter().find(|block| block["type"] == "text"))
                .and_then(|block| block["text"].as_str())
                .ok_or_else(|| CallError::Malformed("the result has no text".to_owned()))?;
            serde_json::from_str(text).map_err(|error| CallError::Malformed(format!("the result is not JSON: {error}")))?
        }
    };
    if reply["isError"] == true || document["status"] == "failed" {
        return Err(CallError::Failed(document));
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_reply_is_its_json_document() {
        let reply = json!({"content": [{"type": "text", "text": "{\"status\":\"complete\",\"functions\":[]}"}]});
        assert_eq!(document(&reply), Ok(json!({"status": "complete", "functions": []})));
        let structured = json!({"content": [{"type": "text", "text": "ignored"}], "structuredContent": {"status": "partial"}});
        assert_eq!(document(&structured), Ok(json!({"status": "partial"})));
    }

    #[test]
    fn a_failure_keeps_zwords_document() {
        let reply =
            json!({"isError": true, "content": [{"type": "text", "text": "{\"status\":\"failed\",\"message\":\"no such function\"}"}]});
        let error = document(&reply).unwrap_err();
        assert_eq!(error.message(), "no such function");
        assert!(matches!(error, CallError::Failed(document) if document["status"] == "failed"));
    }

    #[test]
    fn a_reply_without_a_document_is_malformed() {
        assert!(matches!(document(&json!({"content": []})), Err(CallError::Malformed(_))));
        assert!(matches!(document(&json!({"content": [{"type": "text", "text": "not json"}]})), Err(CallError::Malformed(_))));
    }
}
