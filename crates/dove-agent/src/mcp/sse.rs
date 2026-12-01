//! The HTTP+SSE transport of MCP revision 2024-11-05, for servers that
//! never moved to streamable HTTP: a GET opens an event stream whose first
//! `endpoint` event names where to POST messages; the server's messages
//! arrive as `message` events on the stream.

use std::{collections::HashMap, time::Duration};

use rmcp::{
    RoleClient,
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::Transport,
};
use tokio::sync::mpsc;

use super::connect::Failure;

/// How long the server may take to name its message endpoint.
const ENDPOINT_WAIT: Duration = Duration::from_secs(15);
/// Largest event accepted.
const MAX_EVENT: usize = 16 * 1024 * 1024;

pub(super) struct LegacySse {
    client: reqwest::Client,
    endpoint: String,
    headers: reqwest::header::HeaderMap,
    incoming: mpsc::Receiver<RxJsonRpcMessage<RoleClient>>,
    reader: tokio::task::JoinHandle<()>,
}

/// A failed POST or a broken stream.
#[derive(Debug)]
pub(super) struct SseError(String);

impl std::fmt::Display for SseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SseError {}

impl LegacySse {
    /// Open the event stream at `url` and wait for its endpoint.
    pub async fn open(
        url: &str,
        headers: HashMap<http::HeaderName, http::HeaderValue>,
        token: Option<&str>,
    ) -> Result<Self, Failure> {
        let mut header_map = reqwest::header::HeaderMap::new();
        for (name, value) in headers {
            header_map.insert(name, value);
        }
        if let Some(token) = token
            && let Ok(value) = http::HeaderValue::try_from(format!("Bearer {token}"))
        {
            header_map.insert(http::header::AUTHORIZATION, value);
        }
        let client = reqwest::Client::builder()
            .build()
            .map_err(|error| Failure::Other(format!("no HTTP client: {error} (while connecting)")))?;
        let mut response = client
            .get(url)
            .headers(header_map.clone())
            .header(http::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|error| Failure::Other(format!("{} (while connecting)", super::hub::human_error(&error_text(&error)))))?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            return Err(Failure::SignIn);
        }
        if !(200..300).contains(&status) {
            return Err(Failure::Other(format!("the server answered HTTP {status} to the event stream (while connecting)")));
        }
        let base = url::Url::parse(url).map_err(|error| Failure::Other(format!("bad URL: {error}")))?;
        let mut events = EventReader::default();
        let endpoint = tokio::time::timeout(ENDPOINT_WAIT, async {
            loop {
                for (event, data) in events.take() {
                    if event == "endpoint" {
                        return Ok(data);
                    }
                }
                match response.chunk().await {
                    Ok(Some(chunk)) => events.push(&chunk).map_err(Failure::Other)?,
                    Ok(None) => return Err(Failure::Other("the event stream ended before naming an endpoint (while connecting)".into())),
                    Err(error) => return Err(Failure::Other(format!("{} (while connecting)", error_text(&error)))),
                }
            }
        })
        .await
        .map_err(|_| Failure::TimedOut("the server never named its message endpoint (while connecting)".into()))??;
        let endpoint = base.join(endpoint.trim()).map_err(|error| Failure::Other(format!("bad message endpoint: {error}")))?;
        if endpoint.origin() != base.origin() {
            return Err(Failure::Other("the server named a message endpoint on another site; refused".into()));
        }

        let (sender, incoming) = mpsc::channel(64);
        let reader = tokio::spawn(async move {
            loop {
                for (event, data) in events.take() {
                    if event != "message" {
                        continue;
                    }
                    match serde_json::from_str::<RxJsonRpcMessage<RoleClient>>(&data) {
                        Ok(message) => {
                            if sender.send(message).await.is_err() {
                                return;
                            }
                        },
                        Err(error) => log::debug!("MCP event stream: unreadable message ({error})"),
                    }
                }
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if let Err(error) = events.push(&chunk) {
                            log::debug!("MCP event stream: {error}");
                            return;
                        }
                    },
                    _ => return,
                }
            }
        });
        Ok(Self { client, endpoint: endpoint.to_string(), headers: header_map, incoming, reader })
    }
}

impl Transport<RoleClient> for LegacySse {
    type Error = SseError;

    fn send(&mut self, item: TxJsonRpcMessage<RoleClient>) -> impl Future<Output = Result<(), SseError>> + Send + 'static {
        let request = self.client.post(&self.endpoint).headers(self.headers.clone());
        async move {
            let body = serde_json::to_vec(&item).map_err(|error| SseError(error.to_string()))?;
            let response = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(|error| SseError(error_text(&error)))?;
            let status = response.status().as_u16();
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err(SseError(format!("HTTP {status} {}", response.status().canonical_reason().unwrap_or_default())))
            }
        }
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.incoming.recv()
    }

    async fn close(&mut self) -> Result<(), SseError> {
        self.reader.abort();
        self.incoming.close();
        Ok(())
    }
}

impl Drop for LegacySse {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn error_text(error: &reqwest::Error) -> String {
    super::connect::error_chain(error)
}

/// Server-sent events parsed from a byte stream: `(event, data)` pairs,
/// `message` when the event names no type.
#[derive(Default)]
struct EventReader {
    buffer: Vec<u8>,
    event: String,
    data: Vec<String>,
    ready: Vec<(String, String)>,
}

impl EventReader {
    fn push(&mut self, chunk: &[u8]) -> Result<(), String> {
        self.buffer.extend_from_slice(chunk);
        while let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            self.line(line.trim_end_matches(['\n', '\r']));
        }
        if self.buffer.len() + self.data.iter().map(String::len).sum::<usize>() > MAX_EVENT {
            return Err("an event exceeded 16 MiB".into());
        }
        Ok(())
    }

    fn line(&mut self, line: &str) {
        if line.is_empty() {
            if !self.data.is_empty() {
                let event = if self.event.is_empty() { "message".to_owned() } else { std::mem::take(&mut self.event) };
                self.ready.push((event, self.data.join("\n")));
            }
            self.event.clear();
            self.data.clear();
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = value.to_owned(),
            "data" => self.data.push(value.to_owned()),
            _ => {},
        }
    }

    fn take(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.ready)
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn events_are_parsed_across_chunks() {
        let mut reader = EventReader::default();
        reader.push(b": comment\r\nevent: endpoint\r\ndata: /messages?s=1\r\n\r\nda").unwrap();
        assert_eq!(reader.take(), [("endpoint".to_owned(), "/messages?s=1".to_owned())]);
        reader.push(b"ta: {\"a\":\ndata: 1}\n\n").unwrap();
        assert_eq!(reader.take(), [("message".to_owned(), "{\"a\":\n1}".to_owned())]);
    }
}
