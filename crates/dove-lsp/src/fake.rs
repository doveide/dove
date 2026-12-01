//! Test support: in-memory pipes and the far end of a connection, which a
//! test scripts by hand (read what the client sent, answer it).

use std::{
    collections::VecDeque,
    io::{self, BufReader, Read, Write},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    Client, Event,
    transport::{read_message, write_message},
};

/// How long a test waits for a message before failing.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct PipeState {
    bytes: VecDeque<u8>,
    closed: bool,
}

#[derive(Default)]
struct Pipe {
    state: Mutex<PipeState>,
    changed: Condvar,
}

pub(crate) struct PipeReader(Arc<Pipe>);
pub(crate) struct PipeWriter(Arc<Pipe>);

/// A one-way in-memory pipe. Reads block until bytes arrive; dropping the
/// writer is end-of-file.
pub(crate) fn pipe() -> (PipeReader, PipeWriter) {
    let pipe = Arc::new(Pipe::default());
    (PipeReader(pipe.clone()), PipeWriter(pipe))
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = self.0.state.lock().unwrap();
        while state.bytes.is_empty() && !state.closed {
            state = self.0.changed.wait(state).unwrap();
        }
        let count = buf.len().min(state.bytes.len());
        for (slot, byte) in buf.iter_mut().zip(state.bytes.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.0.state.lock().unwrap();
        if state.closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        state.bytes.extend(buf);
        self.0.changed.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl PipeWriter {
    fn close(&self) {
        self.0.state.lock().unwrap().closed = true;
        self.0.changed.notify_all();
    }
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        self.close();
    }
}

/// The server's end of a connection.
pub(crate) struct Peer {
    incoming: mpsc::Receiver<Value>,
    writer: Option<PipeWriter>,
}

impl Peer {
    /// Pipes for a server: what to read the client from, what to write to it.
    pub(crate) fn new(reader: PipeReader, writer: PipeWriter) -> Self {
        let (sender, incoming) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            while let Ok(Some(body)) = read_message(&mut reader) {
                if sender.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            incoming,
            writer: Some(writer),
        }
    }

    /// The next message the client sent.
    pub(crate) fn recv(&mut self) -> Value {
        self.incoming
            .recv_timeout(TIMEOUT)
            .expect("the client sent nothing")
    }

    /// The next message, if one comes within `timeout`.
    pub(crate) fn try_recv(&mut self, timeout: Duration) -> Option<Value> {
        self.incoming.recv_timeout(timeout).ok()
    }

    pub(crate) fn send(&mut self, message: Value) {
        let body = serde_json::to_vec(&message).unwrap();
        if let Some(writer) = self.writer.as_mut() {
            let _ = write_message(writer, &body);
        }
    }

    pub(crate) fn respond(&mut self, request: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }));
    }

    pub(crate) fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// End the server's output, as a server exiting does.
    pub(crate) fn close(&mut self) {
        self.writer = None;
    }
}

/// Pipes both ways between a client and a scripted server.
pub(crate) fn pipes() -> ((PipeReader, PipeWriter), Peer) {
    let (client_reads, server_writes) = pipe();
    let (server_reads, client_writes) = pipe();
    ((client_reads, client_writes), Peer::new(server_reads, server_writes))
}

/// A client connected to a scripted server, and the client's events.
pub(crate) fn connect(name: &str) -> (Client, Peer, smol::channel::Receiver<Event>) {
    let ((reader, writer), peer) = pipes();
    let (events, receiver) = smol::channel::unbounded();
    (Client::new(name, reader, writer, events), peer, receiver)
}
