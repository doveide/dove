//! Cursor's HTTP/1.1 run transport: `RunSSE` streams the server's frames,
//! `BidiAppend` carries each client message as its own unary call.
//!
//! Cursor also serves an HTTP/2 `Run` bidi stream; dove's HTTP stack is
//! HTTP/1.1, so this pair is its only transport.
//! Both are Cursor's own (the CLI uses RunSSE behind proxies that strip h2).

use std::{
    io::Read as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

use super::{
    BIDI_APPEND_PATH, RUN_SSE_PATH,
    connect::{CursorError, Frame, FrameDecoder, classify_connect_error, frame},
    proto::Enc,
};
use crate::{http, types::Json};

/// A BidiAppend gets this long plus a second per 128 KiB of payload.
const APPEND_BASE_TIMEOUT: Duration = Duration::from_secs(60);
const APPEND_BYTES_PER_SECOND: usize = 128 * 1024;
/// Error bodies are read up to this size.
const ERROR_BODY_LIMIT: u64 = 64 * 1024;

/// What the run's server side did.
#[derive(Debug)]
pub(crate) enum Event {
    Frame(Frame),
    /// The response body ended.
    End,
    /// RunSSE or a BidiAppend failed.
    Failed(CursorError),
}

/// One open run.
pub(crate) struct RunTransport {
    events: Receiver<Event>,
    appends: Option<Sender<Vec<u8>>>,
    closed: Arc<AtomicBool>,
}

impl RunTransport {
    /// Open RunSSE for `request_id` and start the appender. `headers` are the
    /// run's (bearer, client version, ...); appends reuse them with an
    /// unframed `application/proto` body.
    pub fn open(base_url: &str, headers: Vec<(String, String)>, request_id: &str) -> Self {
        let (events_tx, events) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let base_url = base_url.trim_end_matches('/').to_owned();

        let mut id = Enc::new();
        id.string(1, request_id);
        let request_id_bytes = id.finish();

        {
            let events_tx = events_tx.clone();
            let closed = closed.clone();
            let headers = headers.clone();
            let url = format!("{base_url}{RUN_SSE_PATH}");
            let body = frame(&request_id_bytes, 0);
            thread::Builder::new()
                .name("cursor-runsse".into())
                .spawn(move || read_run(&url, &headers, &body, &closed, &events_tx))
                .expect("spawn cursor RunSSE reader");
        }

        let (appends_tx, appends_rx) = mpsc::channel::<Vec<u8>>();
        {
            let closed = closed.clone();
            let url = format!("{base_url}{BIDI_APPEND_PATH}");
            let headers: Vec<(String, String)> = headers
                .into_iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                .chain([("content-type".to_owned(), "application/proto".to_owned())])
                .collect();
            thread::Builder::new()
                .name("cursor-bidiappend".into())
                .spawn(move || append_loop(&url, &headers, &request_id_bytes, &appends_rx, &closed, &events_tx))
                .expect("spawn cursor BidiAppend writer");
        }

        Self { events, appends: Some(appends_tx), closed }
    }

    /// Queue one `AgentClientMessage`. Appends go out in order, numbered
    /// from 0; nothing is sent once the run is closed or ended.
    pub fn send(&self, message: Vec<u8>) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        if let Some(appends) = &self.appends {
            let _ = appends.send(message);
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    /// Stop sending after the server's end frame (RunSSE's request body is
    /// complete; appends are separate calls).
    pub fn end(&mut self) {
        self.appends = None;
    }

    /// Stop reading and sending. The reader notices at its next read.
    pub fn close(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.appends = None;
    }
}

impl Drop for RunTransport {
    fn drop(&mut self) {
        self.close();
    }
}

fn read_run(url: &str, headers: &[(String, String)], body: &[u8], closed: &AtomicBool, events: &Sender<Event>) {
    let mut request = http::agent().post(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = match request.send(body) {
        Ok(response) => response,
        Err(error) => {
            let _ = events.send(Event::Failed(network(&error.to_string())));
            return;
        }
    };
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = response.into_body().into_reader().take(ERROR_BODY_LIMIT).read_to_string(&mut text);
        let _ = events.send(Event::Failed(http_failure("Cursor RunSSE", status, &text)));
        return;
    }
    let mut reader = response.into_body().into_reader();
    let mut decoder = FrameDecoder::default();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        if closed.load(Ordering::SeqCst) {
            return;
        }
        match reader.read(&mut chunk) {
            Ok(0) => {
                if !closed.load(Ordering::SeqCst) {
                    let _ = events.send(Event::End);
                }
                return;
            }
            Ok(read) => {
                decoder.push(&chunk[..read]);
                while let Some(frame) = decoder.next_frame() {
                    if events.send(Event::Frame(frame)).is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                if !closed.load(Ordering::SeqCst) {
                    let _ = events.send(Event::Failed(network(&error.to_string())));
                }
                return;
            }
        }
    }
}

fn append_loop(
    url: &str,
    headers: &[(String, String)],
    request_id: &[u8],
    appends: &Receiver<Vec<u8>>,
    closed: &AtomicBool,
    events: &Sender<Event>,
) {
    let mut seqno: i64 = 0;
    while let Ok(data) = appends.recv() {
        if closed.load(Ordering::SeqCst) {
            return;
        }
        let mut body = Enc::new();
        body.bytes_always(2, request_id).int(3, seqno).bytes(4, &data);
        seqno += 1;
        let timeout =
            APPEND_BASE_TIMEOUT + Duration::from_secs(data.len().div_ceil(APPEND_BYTES_PER_SECOND) as u64);
        let mut request = http::agent().post(url).config().timeout_global(Some(timeout)).build();
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let failure = match request.send(&body.finish()) {
            Ok(response) => {
                let status = response.status().as_u16();
                if (200..300).contains(&status) {
                    continue;
                }
                let mut text = String::new();
                let _ = response.into_body().into_reader().take(ERROR_BODY_LIMIT).read_to_string(&mut text);
                http_failure("Cursor BidiAppend", status, &text)
            }
            Err(error) => network(&error.to_string()),
        };
        if !closed.load(Ordering::SeqCst) {
            let _ = events.send(Event::Failed(failure));
        }
        return;
    }
}

fn network(detail: &str) -> CursorError {
    CursorError { status: None, code: None, aborted: false, message: format!("network error: {detail}") }
}

/// A non-2xx answer: its Connect error JSON when it has one.
fn http_failure(what: &str, status: u16, body: &str) -> CursorError {
    if let Ok(error) = serde_json::from_str::<Json>(body)
        && error.is_object()
        && (error.get("code").is_some() || error.get("details").is_some())
    {
        let mut classified = classify_connect_error(&error);
        classified.status = classified.status.or(Some(status));
        return classified;
    }
    let detail = http::error_body_detail(body);
    CursorError {
        status: Some(status),
        code: None,
        aborted: false,
        message: if detail.is_empty() {
            format!("{what} failed with HTTP {status}")
        } else {
            format!("{what} failed: {detail}")
        },
    }
}
