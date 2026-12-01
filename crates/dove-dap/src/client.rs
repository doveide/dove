//! One connection to a debug adapter.
//!
//! The adapter runs as a child process speaking DAP over its stdio, or
//! listening on a TCP port it was told (Delve, js-debug, CodeLLDB). A reader
//! thread parses what it sends: responses go to the request that waits for
//! them (matched by `request_seq`, see [`Pending`]), events and the
//! adapter's own requests go to [`Client::events`] in order.

use std::{
    collections::HashMap,
    fmt,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;
use smol::channel::{self, Receiver, Sender};

use crate::{
    adapter::{AdapterCommand, AdapterId, Connect},
    protocol::{Event, Message, Request, Response},
    transport,
};

/// How long a TCP adapter gets to start listening.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a request waits for its response unless the caller says
/// otherwise.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a request got no successful response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientError {
    /// The adapter answered with `success: false`.
    Failed { command: String, message: String },
    /// The connection ended (the adapter exited or closed it).
    Closed(String),
    /// No response in time.
    Timeout(String),
    /// Starting or writing to the adapter failed.
    Io(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Failed { message, .. } => f.write_str(message),
            ClientError::Closed(reason) => write!(f, "the debug adapter closed the connection: {reason}"),
            ClientError::Timeout(command) => write!(f, "the debug adapter did not answer {command} in time"),
            ClientError::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ClientError {}

/// What the adapter sends besides responses, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientEvent {
    Event(Event),
    /// A reverse request (`runInTerminal`, `startDebugging`); answer it with
    /// [`Client::respond`].
    Request(Request),
    /// A line the adapter process wrote to stderr (or stdout, for adapters
    /// that talk over TCP).
    Log(String),
    /// The connection ended; `Some` with the reason when it broke.
    Closed(Option<String>),
}

type Waiter = Sender<Result<Response, ClientError>>;

/// Requests waiting for their responses, by sequence number.
#[derive(Default)]
pub struct Pending {
    inner: Mutex<PendingInner>,
}

#[derive(Default)]
struct PendingInner {
    waiters: HashMap<i64, (String, Waiter)>,
    /// Set once the connection ended: later requests fail at once.
    closed: Option<String>,
}

impl Pending {
    /// Wait for the response to request `seq`.
    pub fn register(&self, seq: i64, command: &str) -> Result<Receiver<Result<Response, ClientError>>, ClientError> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(reason) = &inner.closed {
            return Err(ClientError::Closed(reason.clone()));
        }
        let (tx, rx) = channel::bounded(1);
        inner.waiters.insert(seq, (command.to_owned(), tx));
        Ok(rx)
    }

    /// Stop waiting for `seq` (its request could not be sent).
    pub fn forget(&self, seq: i64) {
        self.inner.lock().unwrap().waiters.remove(&seq);
    }

    /// Hand `response` to the request it answers. Returns it back when no
    /// request waits for it (answered twice, or never asked).
    pub fn resolve(&self, response: Response) -> Option<Response> {
        let waiter = self.inner.lock().unwrap().waiters.remove(&response.request_seq);
        let Some((command, waiter)) = waiter else {
            return Some(response);
        };
        if command != response.command {
            log::debug!(
                "dap: response to {command} (seq {}) says it answers {}",
                response.request_seq,
                response.command
            );
        }
        let result = if response.success {
            Ok(response)
        } else {
            Err(ClientError::Failed {
                message: response.error_text(),
                command,
            })
        };
        let _ = waiter.try_send(result);
        None
    }

    /// The connection ended: fail every waiting request and any later one.
    pub fn close(&self, reason: &str) {
        let waiters = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed.get_or_insert_with(|| reason.to_owned());
            std::mem::take(&mut inner.waiters)
        };
        for (_, (_, waiter)) in waiters {
            let _ = waiter.try_send(Err(ClientError::Closed(reason.to_owned())));
        }
    }

    /// How many requests wait.
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().waiters.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A request on its way: await [`Self::wait`] for the response's body.
pub struct PendingResponse {
    command: String,
    rx: Receiver<Result<Response, ClientError>>,
}

impl PendingResponse {
    /// The response's body, or why there is none, waiting at most `timeout`.
    pub async fn wait(self, timeout: Duration) -> Result<Value, ClientError> {
        let command = self.command;
        let rx = self.rx;
        let response = smol::future::or(
            async {
                match rx.recv().await {
                    Ok(result) => result,
                    Err(_) => Err(ClientError::Closed("the connection ended".into())),
                }
            },
            async {
                smol::Timer::after(timeout).await;
                Err(ClientError::Timeout(command.clone()))
            },
        )
        .await?;
        Ok(response.body)
    }
}

/// A connection to a debug adapter. Dropping it kills the adapter process.
pub struct Client {
    adapter: AdapterId,
    writer: Mutex<Box<dyn Write + Send>>,
    next_seq: AtomicI64,
    pending: Arc<Pending>,
    events: Receiver<ClientEvent>,
    initialized: Receiver<()>,
    child: Mutex<Option<Child>>,
    /// Where a TCP adapter listens, for more sessions on the same adapter
    /// (js-debug's child sessions).
    address: Option<SocketAddr>,
}

impl Client {
    /// Start the adapter `command` describes (in `cwd`) and connect to it.
    /// Blocking: a TCP adapter is waited for until it listens.
    pub fn start(command: &AdapterCommand, cwd: Option<&Path>) -> Result<Client, ClientError> {
        let port = match command.connect {
            Connect::Stdio => None,
            Connect::Tcp => Some(free_port().map_err(|err| ClientError::Io(format!("no free port: {err}")))?),
        };
        let args: Vec<String> = command
            .args
            .iter()
            .map(|arg| match port {
                Some(port) => arg.replace("{port}", &port.to_string()),
                None => arg.clone(),
            })
            .collect();
        let mut process = Command::new(&command.program);
        process.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(cwd) = cwd.filter(|cwd| cwd.is_dir()) {
            process.current_dir(cwd);
        }
        for (key, value) in &command.env {
            process.env(key, value);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            process.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = process
            .spawn()
            .map_err(|err| ClientError::Io(format!("could not start {}: {err}", command.program.display())))?;
        let (events_tx, events_rx) = channel::unbounded();
        let stderr = child.stderr.take().expect("piped");
        forward_log(stderr, events_tx.clone());
        match port {
            None => {
                let stdin = child.stdin.take().expect("piped");
                let stdout = child.stdout.take().expect("piped");
                Ok(Self::wire(command.id, Box::new(stdin), stdout, events_tx, events_rx, Some(child), None))
            }
            Some(port) => {
                forward_log(child.stdout.take().expect("piped"), events_tx.clone());
                let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let stream = match connect_retrying(address, &mut child) {
                    Ok(stream) => stream,
                    Err(err) => {
                        kill(&mut child);
                        return Err(err);
                    }
                };
                let reader = stream
                    .try_clone()
                    .map_err(|err| ClientError::Io(format!("socket: {err}")))?;
                Ok(Self::wire(
                    command.id,
                    Box::new(stream),
                    reader,
                    events_tx,
                    events_rx,
                    Some(child),
                    Some(address),
                ))
            }
        }
    }

    /// Connect to an adapter that already listens at `address` (another
    /// session on a running js-debug, or a test's fake adapter).
    pub fn connect(adapter: AdapterId, address: SocketAddr) -> Result<Client, ClientError> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))
            .map_err(|err| ClientError::Io(format!("could not connect to {address}: {err}")))?;
        let _ = stream.set_nodelay(true);
        let reader = stream
            .try_clone()
            .map_err(|err| ClientError::Io(format!("socket: {err}")))?;
        let (events_tx, events_rx) = channel::unbounded();
        Ok(Self::wire(adapter, Box::new(stream), reader, events_tx, events_rx, None, Some(address)))
    }

    fn wire(
        adapter: AdapterId,
        writer: Box<dyn Write + Send>,
        reader: impl Read + Send + 'static,
        events_tx: Sender<ClientEvent>,
        events_rx: Receiver<ClientEvent>,
        child: Option<Child>,
        address: Option<SocketAddr>,
    ) -> Client {
        let pending = Arc::new(Pending::default());
        let (initialized_tx, initialized_rx) = channel::bounded(1);
        let reader_pending = pending.clone();
        thread::Builder::new()
            .name(format!("dap-{}", adapter.short()))
            .spawn(move || read_loop(BufReader::new(reader), reader_pending, events_tx, initialized_tx))
            .expect("spawn the DAP reader");
        Client {
            adapter,
            writer: Mutex::new(writer),
            next_seq: AtomicI64::new(1),
            pending,
            events: events_rx,
            initialized: initialized_rx,
            child: Mutex::new(child),
            address,
        }
    }

    pub fn adapter(&self) -> AdapterId {
        self.adapter
    }

    /// Where a TCP adapter listens.
    pub fn address(&self) -> Option<SocketAddr> {
        self.address
    }

    /// The adapter process's id.
    pub fn pid(&self) -> Option<u32> {
        self.child.lock().unwrap().as_ref().map(Child::id)
    }

    /// Events and reverse requests, in the order the adapter sent them.
    pub fn events(&self) -> Receiver<ClientEvent> {
        self.events.clone()
    }

    /// Resolves once the adapter sent `initialized` (also delivered through
    /// [`Self::events`]).
    pub async fn initialized(&self, timeout: Duration) -> Result<(), ClientError> {
        let rx = self.initialized.clone();
        smol::future::or(
            async {
                rx.recv()
                    .await
                    .map_err(|_| ClientError::Closed("the adapter ended before it was initialized".into()))
            },
            async {
                smol::Timer::after(timeout).await;
                Err(ClientError::Timeout("initialized".into()))
            },
        )
        .await
    }

    /// Send a request now; await the returned [`PendingResponse`] for its
    /// response. Sending in order matters (`launch` then `setBreakpoints`), so
    /// it is not itself async.
    pub fn send(&self, command: &str, arguments: Value) -> Result<PendingResponse, ClientError> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let rx = self.pending.register(seq, command)?;
        let message = Message::Request(Request {
            seq,
            command: command.to_owned(),
            arguments,
        });
        if let Err(err) = self.write(&message) {
            self.pending.forget(seq);
            return Err(err);
        }
        Ok(PendingResponse {
            command: command.to_owned(),
            rx,
        })
    }

    /// Send a request and wait (at most [`REQUEST_TIMEOUT`]) for its body.
    pub async fn request(&self, command: &str, arguments: Value) -> Result<Value, ClientError> {
        self.send(command, arguments)?.wait(REQUEST_TIMEOUT).await
    }

    /// Answer the adapter's reverse request.
    pub fn respond(&self, request: &Request, success: bool, body: Value, message: Option<String>) -> Result<(), ClientError> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        self.write(&Message::Response(Response {
            seq,
            request_seq: request.seq,
            success,
            command: request.command.clone(),
            message,
            body,
        }))
    }

    fn write(&self, message: &Message) -> Result<(), ClientError> {
        let body = serde_json::to_vec(message).map_err(|err| ClientError::Io(err.to_string()))?;
        log::trace!("dap -> {}", String::from_utf8_lossy(&body));
        let mut writer = self.writer.lock().unwrap();
        transport::write_message(&mut *writer, &body)
            .map_err(|err| ClientError::Io(format!("could not write to the debug adapter: {err}")))
    }

    /// Whether the adapter process (when dove started one) still runs.
    pub fn is_running(&self) -> bool {
        match self.child.lock().unwrap().as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => true,
        }
    }

    /// Kill the adapter process and everything it started.
    pub fn kill(&self) {
        if let Some(mut child) = self.child.lock().unwrap().take() {
            kill(&mut child);
        }
        self.pending.close("the debug adapter was stopped");
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.kill();
    }
}

fn kill(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(windows)]
    dove_build::kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

/// Read messages until the stream ends, routing each.
fn read_loop(
    mut reader: impl BufRead,
    pending: Arc<Pending>,
    events: Sender<ClientEvent>,
    initialized: Sender<()>,
) {
    let reason = loop {
        let body = match transport::read_message(&mut reader) {
            Ok(Some(body)) => body,
            Ok(None) => break None,
            Err(err) => break Some(err.to_string()),
        };
        log::trace!("dap <- {}", String::from_utf8_lossy(&body));
        let message = match serde_json::from_slice::<Message>(&body) {
            Ok(message) => message,
            Err(err) => {
                log::warn!("dap: unreadable message ({err}): {}", String::from_utf8_lossy(&body));
                continue;
            }
        };
        match message {
            Message::Response(response) => {
                if let Some(response) = pending.resolve(response) {
                    log::debug!("dap: response to no request: {response:?}");
                }
            }
            Message::Event(event) => {
                if event.event == "initialized" {
                    let _ = initialized.try_send(());
                }
                let _ = events.try_send(ClientEvent::Event(event));
            }
            Message::Request(request) => {
                let _ = events.try_send(ClientEvent::Request(request));
            }
        }
    };
    pending.close(reason.as_deref().unwrap_or("the debug adapter exited"));
    let _ = events.try_send(ClientEvent::Closed(reason));
}

/// Forward a process pipe's lines as [`ClientEvent::Log`].
fn forward_log(pipe: impl Read + Send + 'static, events: Sender<ClientEvent>) {
    let _ = thread::Builder::new().name("dap-log".into()).spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line).trim_end().to_owned();
                    if !text.is_empty() && events.try_send(ClientEvent::Log(text)).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

/// A TCP port nothing listens on now.
fn free_port() -> std::io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// Connect to an adapter that is starting to listen, until it does, it
/// exits, or [`CONNECT_TIMEOUT`] passes.
fn connect_retrying(address: SocketAddr, child: &mut Child) -> Result<TcpStream, ClientError> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        match TcpStream::connect_timeout(&address, Duration::from_millis(500)) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Err(err) => {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(ClientError::Io(format!("the debug adapter exited ({status}) before it listened")));
                }
                if Instant::now() >= deadline {
                    return Err(ClientError::Io(format!("the debug adapter never listened on {address}: {err}")));
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Event;
    use serde_json::json;

    fn response(request_seq: i64, command: &str, success: bool) -> Response {
        Response {
            seq: 100 + request_seq,
            request_seq,
            success,
            command: command.into(),
            message: (!success).then(|| "nope".into()),
            body: json!({"n": request_seq}),
        }
    }

    #[test]
    fn responses_find_their_requests_in_any_order() {
        let pending = Pending::default();
        let first = pending.register(1, "threads").unwrap();
        let second = pending.register(2, "stackTrace").unwrap();
        let third = pending.register(3, "evaluate").unwrap();
        assert_eq!(pending.len(), 3);
        assert!(pending.resolve(response(3, "evaluate", false)).is_none());
        assert!(pending.resolve(response(1, "threads", true)).is_none());
        assert_eq!(first.try_recv().unwrap().unwrap().body, json!({"n": 1}));
        assert_eq!(
            third.try_recv().unwrap().unwrap_err(),
            ClientError::Failed {
                command: "evaluate".into(),
                message: "nope".into()
            }
        );
        // Unanswered so far.
        assert!(second.try_recv().is_err());
        // A response to nothing (or answered twice) comes back.
        assert!(pending.resolve(response(1, "threads", true)).is_some());
        assert!(pending.resolve(response(9, "next", true)).is_some());
        assert_eq!(pending.len(), 1);
        pending.close("adapter exited");
        assert_eq!(second.try_recv().unwrap().unwrap_err(), ClientError::Closed("adapter exited".into()));
        assert!(matches!(pending.register(4, "threads"), Err(ClientError::Closed(_))));
    }

    /// A fake adapter on a loopback socket: answers every request after a
    /// delay that makes later requests answer first, and sends events.
    fn fake_adapter() -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut held: Vec<Request> = Vec::new();
            let mut seq = 1000;
            let send = |writer: &mut TcpStream, message: Message| {
                transport::write_message(writer, &serde_json::to_vec(&message).unwrap()).unwrap();
            };
            while let Ok(Some(body)) = transport::read_message(&mut reader) {
                let Message::Request(request) = serde_json::from_slice(&body).unwrap() else {
                    continue;
                };
                if request.command == "initialize" {
                    seq += 1;
                    send(
                        &mut writer,
                        Message::Response(Response {
                            seq,
                            request_seq: request.seq,
                            success: true,
                            command: request.command.clone(),
                            message: None,
                            body: json!({"supportsConfigurationDoneRequest": true}),
                        }),
                    );
                    seq += 1;
                    send(
                        &mut writer,
                        Message::Event(Event {
                            seq,
                            event: "initialized".into(),
                            body: Value::Null,
                        }),
                    );
                    seq += 1;
                    send(
                        &mut writer,
                        Message::Request(Request {
                            seq,
                            command: "startDebugging".into(),
                            arguments: json!({"request": "launch", "configuration": {}}),
                        }),
                    );
                    continue;
                }
                // Hold two requests, then answer them newest first.
                held.push(request);
                if held.len() == 2 {
                    for request in held.drain(..).rev() {
                        seq += 1;
                        send(
                            &mut writer,
                            Message::Response(Response {
                                seq,
                                request_seq: request.seq,
                                success: request.command != "fail",
                                command: request.command.clone(),
                                message: Some("it failed".into()),
                                body: json!({"echo": request.arguments}),
                            }),
                        );
                    }
                }
            }
        });
        address
    }

    #[test]
    fn a_client_matches_out_of_order_responses_and_routes_events() {
        let client = Client::connect(AdapterId::LldbDap, fake_adapter()).unwrap();
        smol::block_on(async {
            let capabilities = client.request("initialize", json!({"adapterID": "x"})).await.unwrap();
            assert_eq!(capabilities["supportsConfigurationDoneRequest"], json!(true));
            client.initialized(Duration::from_secs(5)).await.unwrap();
            let events = client.events();
            let ClientEvent::Event(event) = events.recv().await.unwrap() else {
                panic!("expected the initialized event")
            };
            assert_eq!(event.event, "initialized");
            let ClientEvent::Request(reverse) = events.recv().await.unwrap() else {
                panic!("expected the reverse request")
            };
            assert_eq!(reverse.command, "startDebugging");

            let a = client.send("threads", json!({"a": 1})).unwrap();
            let b = client.send("fail", json!({"b": 2})).unwrap();
            assert_eq!(
                b.wait(Duration::from_secs(5)).await.unwrap_err(),
                ClientError::Failed {
                    command: "fail".into(),
                    message: "it failed".into()
                }
            );
            assert_eq!(
                a.wait(Duration::from_secs(5)).await.unwrap(),
                json!({"echo": {"a": 1}})
            );
            // One held request never answered: the timeout fires.
            let lone = client.send("next", json!({})).unwrap();
            assert_eq!(
                lone.wait(Duration::from_millis(100)).await.unwrap_err(),
                ClientError::Timeout("next".into())
            );
        });
    }
}
