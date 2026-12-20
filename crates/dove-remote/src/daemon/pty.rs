//! One daemon-owned PTY: the child, its scrollback, and the (at most one)
//! attached client.
//!
//! Each session runs two threads: a reader that appends PTY output to the
//! scrollback and forwards it to the attachment, and a waiter that collects
//! the exit code. Output is written to the client outside the session lock,
//! so a slow client delays only its own session, and only up to the socket
//! write timeout.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::lock;
use super::now_ms;
use super::protocol::{ServerMsg, SessionInfo, SpawnSpec, write_control, write_data};
use super::ring::{SCROLLBACK_CAP, Scrollback};

/// How long after the child exits the reader may still drain output before
/// the exit is announced anyway (a backgrounded grandchild can hold the PTY
/// open indefinitely).
const READER_GRACE: Duration = Duration::from_secs(2);

/// Windows' inbox ConPTY, created with `PSEUDOCONSOLE_INHERIT_CURSOR` (which
/// portable-pty always sets), opens with this cursor position query and holds
/// the child until it is answered. A session must run without a client, and
/// its fresh screen has the cursor at the home position, so the daemon
/// answers it and keeps it out of the scrollback.
const STARTUP_CURSOR_QUERY: &[u8] = b"\x1b[6n";
const HOME_CURSOR_REPORT: &[u8] = b"\x1b[1;1R";

/// The attached client's side of a session: the attach connection's socket.
pub(crate) struct Slot {
    pub(crate) id: u64,
    stream: TcpStream,
    /// Held for a whole frame, and across the replay on attach, so live
    /// output can't interleave with or overtake it.
    write: Mutex<()>,
}

impl Slot {
    pub(crate) fn new(id: u64, stream: TcpStream) -> Arc<Slot> {
        Arc::new(Slot { id, stream, write: Mutex::new(()) })
    }

    fn send_data(&self, bytes: &[u8]) -> io::Result<()> {
        let _guard = lock(&self.write);
        write_data(&mut &self.stream, bytes)
    }

    fn send_control(&self, msg: &ServerMsg) -> io::Result<()> {
        let _guard = lock(&self.write);
        write_control(&mut &self.stream, msg)
    }

    /// Ends the attachment; the client sees `Closed`.
    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

struct State {
    scrollback: Scrollback,
    last_output_ms: u64,
    slot: Option<Arc<Slot>>,
    detached_ms: Option<u64>,
    reader_done: bool,
    /// Announced exit: set once, after the output.
    exit_code: Option<i32>,
}

pub(crate) struct Session {
    pub(crate) id: u64,
    host: String,
    group: String,
    title: String,
    program: String,
    args: Vec<String>,
    cwd: Option<std::path::PathBuf>,
    started_ms: u64,
    state: Mutex<State>,
    reader_finished: Condvar,
    /// Taken (closing the PTY) when the child exits or is killed.
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl Session {
    pub(crate) fn spawn(id: u64, spec: &SpawnSpec) -> anyhow::Result<Arc<Session>> {
        let pair =
            native_pty_system().openpty(PtySize { rows: spec.rows.max(1), cols: spec.cols.max(1), pixel_width: 0, pixel_height: 0 })?;
        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in &spec.env {
            cmd.env(key, value);
        }
        let mut child = pair.slave.spawn_command(cmd)?;
        // Our copy of the slave would keep the PTY open after the child exits.
        drop(pair.slave);
        let killer = child.clone_killer();
        let started = (|| {
            let reader = pair.master.try_clone_reader()?;
            let writer = pair.master.take_writer()?;
            let now = now_ms();
            let session = Arc::new(Session {
                id,
                host: spec.host.clone(),
                group: spec.group.clone(),
                title: spec.title.clone(),
                program: spec.program.clone(),
                args: spec.args.clone(),
                cwd: spec.cwd.clone(),
                started_ms: now,
                state: Mutex::new(State {
                    scrollback: Scrollback::new(SCROLLBACK_CAP),
                    last_output_ms: now,
                    slot: None,
                    detached_ms: None,
                    reader_done: false,
                    exit_code: None,
                }),
                reader_finished: Condvar::new(),
                master: Mutex::new(Some(pair.master)),
                writer: Mutex::new(writer),
                killer: Mutex::new(killer),
            });
            let for_reader = session.clone();
            thread::Builder::new().name(format!("dove-daemon-pty-{id}")).spawn(move || for_reader.read_output(reader))?;
            anyhow::Ok(session)
        })();
        let session = match started {
            Ok(session) => session,
            Err(err) => {
                let _ = child.kill();
                return Err(err);
            }
        };
        let for_waiter = session.clone();
        if let Err(err) = thread::Builder::new().name(format!("dove-daemon-wait-{id}")).spawn(move || for_waiter.wait_child(child)) {
            session.kill();
            return Err(err.into());
        }
        Ok(session)
    }

    fn read_output(&self, mut reader: Box<dyn Read + Send>) {
        let mut buf = vec![0u8; 64 << 10];
        // Bytes of the session's first output held back while they could
        // still be the start of the startup query.
        let mut held = 0;
        let mut startup = cfg!(windows);
        loop {
            let n = match reader.read(&mut buf[held..]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // ConPTY reports a closed pseudoconsole as a broken pipe.
                Err(_) => break,
            };
            let mut chunk = &buf[..held + n];
            if startup {
                if chunk.len() < STARTUP_CURSOR_QUERY.len() && STARTUP_CURSOR_QUERY.starts_with(chunk) {
                    held = chunk.len();
                    continue;
                }
                startup = false;
                held = 0;
                if let Some(rest) = chunk.strip_prefix(STARTUP_CURSOR_QUERY) {
                    if let Err(err) = self.write_input(HOME_CURSOR_REPORT) {
                        log::debug!("daemon session {}: answering the console's cursor query failed: {err}", self.id);
                    }
                    if rest.is_empty() {
                        continue;
                    }
                    chunk = rest;
                }
            }
            let slot = {
                let mut st = lock(&self.state);
                st.scrollback.push(chunk);
                st.last_output_ms = now_ms();
                st.slot.clone()
            };
            if let Some(slot) = slot
                && slot.send_data(chunk).is_err()
            {
                log::debug!("daemon session {}: attachment too slow or gone, detaching", self.id);
                self.detach(slot.id);
            }
        }
        lock(&self.state).reader_done = true;
        self.reader_finished.notify_all();
    }

    fn wait_child(&self, mut child: Box<dyn Child + Send + Sync>) {
        let code = match child.wait() {
            Ok(status) => status.exit_code() as i32,
            Err(err) => {
                log::warn!("daemon session {}: waiting for the child failed: {err}", self.id);
                -1
            }
        };
        // On Windows the reader only sees EOF once the pseudoconsole closes.
        drop(lock(&self.master).take());
        let st = lock(&self.state);
        let (mut st, _) = self
            .reader_finished
            .wait_timeout_while(st, READER_GRACE, |st| !st.reader_done)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.exit_code.is_some() {
            return;
        }
        st.exit_code = Some(code);
        let slot = st.slot.clone();
        drop(st);
        if let Some(slot) = slot
            && slot.send_control(&ServerMsg::Exited { code }).is_err()
        {
            self.detach(slot.id);
        }
    }

    /// Makes `slot` the session's attachment, stealing it from any previous
    /// one, and sends the `Attached` reply, the replay, and the exit if the
    /// child is gone. The snapshot and the registration happen under one
    /// lock, so the replay plus live output is exactly the PTY's output.
    pub(crate) fn attach(&self, slot: &Arc<Slot>, cols: u16, rows: u16) -> io::Result<()> {
        let write_guard = lock(&slot.write);
        let (info, offline_ms, replay, exit_code, previous) = {
            let mut st = lock(&self.state);
            let now = now_ms();
            let offline_ms = match (&st.slot, st.detached_ms) {
                (None, Some(detached)) => Some(now.saturating_sub(detached)),
                _ => None,
            };
            let previous = st.slot.replace(slot.clone());
            st.detached_ms = None;
            (self.info_locked(&st), offline_ms, st.scrollback.snapshot(), st.exit_code, previous)
        };
        if let Some(previous) = previous {
            previous.close();
        }
        let sent = (|| {
            let mut stream = &slot.stream;
            write_control(&mut stream, &ServerMsg::Attached { info: Box::new(info), offline_ms, replay_len: replay.len() as u64 })?;
            if !replay.is_empty() {
                write_data(&mut stream, &replay)?;
            }
            if let Some(code) = exit_code {
                write_control(&mut stream, &ServerMsg::Exited { code })?;
            }
            io::Result::Ok(())
        })();
        drop(write_guard);
        if let Err(err) = sent {
            self.detach(slot.id);
            return Err(err);
        }
        self.resize(cols, rows)
    }

    /// Ends attachment `slot_id` if it is still the current one.
    pub(crate) fn detach(&self, slot_id: u64) {
        let slot = {
            let mut st = lock(&self.state);
            if st.slot.as_ref().is_none_or(|slot| slot.id != slot_id) {
                return;
            }
            st.detached_ms = Some(now_ms());
            st.slot.take()
        };
        if let Some(slot) = slot {
            slot.close();
        }
    }

    pub(crate) fn write_input(&self, bytes: &[u8]) -> io::Result<()> {
        let mut writer = lock(&self.writer);
        writer.write_all(bytes)?;
        writer.flush()
    }

    /// A no-op once the child has exited.
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        match lock(&self.master).as_ref() {
            Some(master) => {
                master.resize(PtySize { rows: rows.max(1), cols: cols.max(1), pixel_width: 0, pixel_height: 0 }).map_err(io::Error::other)
            }
            None => Ok(()),
        }
    }

    /// Ends the attachment, kills the child and closes the PTY. The
    /// attachment ends first, so the client sees `Closed` and never the exit
    /// the kill itself causes: the waiter can collect that exit before this
    /// returns.
    pub(crate) fn kill(&self) {
        let slot = lock(&self.state).slot.take();
        if let Some(slot) = slot {
            slot.close();
        }
        // Fails when the child already exited, which is fine.
        let _ = lock(&self.killer).kill();
        drop(lock(&self.master).take());
    }

    /// Whether the program in the session has exited (its exit is known).
    pub(crate) fn exited(&self) -> bool {
        lock(&self.state).exit_code.is_some()
    }

    /// Whether the session has no attached client and has been both detached
    /// and silent for at least `ttl`. A session spawned without ever attaching
    /// uses `started_ms` as its detached timestamp.
    pub(crate) fn is_abandoned(&self, ttl: Duration) -> bool {
        let st = lock(&self.state);
        if st.slot.is_some() {
            return false;
        }
        let ttl_ms = ttl.as_millis().min(u64::MAX as u128) as u64;
        let now = now_ms();
        let detached_at = st.detached_ms.unwrap_or(self.started_ms);
        now.saturating_sub(detached_at) >= ttl_ms && now.saturating_sub(st.last_output_ms) >= ttl_ms
    }

    pub(crate) fn info(&self) -> SessionInfo {
        self.info_locked(&lock(&self.state))
    }

    fn info_locked(&self, st: &State) -> SessionInfo {
        SessionInfo {
            id: self.id,
            host: self.host.clone(),
            group: self.group.clone(),
            title: self.title.clone(),
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            started_ms: self.started_ms,
            last_output_ms: st.last_output_ms,
            attached: st.slot.is_some(),
            detached_ms: st.detached_ms,
            exit_code: st.exit_code,
            scrollback_bytes: st.scrollback.len() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::Weak;
    use std::time::Instant;

    use super::super::protocol::{Frame, parse_control, read_frame};
    use super::*;

    const WAIT: Duration = Duration::from_secs(20);

    /// Signals the child, then returns only once the session has collected
    /// its exit: the order a busy machine can produce on its own.
    #[derive(Debug)]
    struct KillerThatWaits {
        inner: Box<dyn ChildKiller + Send + Sync>,
        session: Weak<Session>,
    }

    impl ChildKiller for KillerThatWaits {
        fn kill(&mut self) -> io::Result<()> {
            // Not `?`: portable-pty's Windows killer reports a kill that
            // worked as an error. A kill that failed shows as the timeout.
            let killed = self.inner.kill();
            let deadline = Instant::now() + WAIT;
            while self.session.upgrade().is_some_and(|session| !session.exited()) {
                assert!(Instant::now() < deadline, "the session never collected the exit");
                thread::sleep(Duration::from_millis(10));
            }
            killed
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(KillerThatWaits { inner: self.inner.clone_killer(), session: self.session.clone() })
        }
    }

    #[test]
    fn a_killed_session_closes_without_reporting_the_exit_it_caused() {
        let (program, args): (&str, &[&str]) = if cfg!(windows) { ("cmd.exe", &["/q", "/k"]) } else { ("sh", &["-c", "exec cat"]) };
        let spec = SpawnSpec {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: Some(std::env::temp_dir()),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            host: "local".into(),
            group: "tests".into(),
            title: "shell".into(),
        };
        let session = Session::spawn(1, &spec).unwrap();
        let inner = lock(&session.killer).clone_killer();
        *lock(&session.killer) = Box::new(KillerThatWaits { inner, session: Arc::downgrade(&session) });

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(WAIT)).unwrap();
        let (daemon_side, _) = listener.accept().unwrap();
        session.attach(&Slot::new(1, daemon_side), 80, 24).unwrap();

        session.kill();
        assert!(session.exited(), "the exit is collected while the kill runs");
        let mut client = &client;
        while let Some(frame) = read_frame(&mut client).expect("the attachment ends with the connection closing") {
            if let Frame::Control(json) = frame {
                let msg: ServerMsg = parse_control(&json).unwrap();
                assert!(!matches!(msg, ServerMsg::Exited { .. }), "the killed session reported {msg:?}");
            }
        }
    }
}
