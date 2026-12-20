//! An in-process daemon in a temp state dir, driven through the public
//! client, with real shells in real PTYs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use std::{io, thread};

use super::protocol::{ClientMsg, ErrorCode, Frame, ServerMsg, read_frame, write_control};
use super::*;

const WAIT: Duration = Duration::from_secs(20);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("dove-daemon-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn spec(program: &str, args: &[&str]) -> SpawnSpec {
    SpawnSpec {
        program: program.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: Some(std::env::temp_dir()),
        env: vec![("DOVE_DAEMON_TEST".into(), "1".into())],
        cols: 80,
        rows: 24,
        host: "local".into(),
        group: "tests".into(),
        title: "shell".into(),
    }
}

/// Prints `dove-marker-1`, then echoes input lines.
fn shell_spec() -> SpawnSpec {
    if cfg!(windows) { spec("cmd.exe", &["/q", "/k", "echo dove-marker-1"]) } else { spec("sh", &["-c", "echo dove-marker-1; exec cat"]) }
}

// The markers as printed. ConPTY also puts the running command (marker
// included) in the window title, which mustn't count: see [`shown`].
const MARKER: &str = "dove-marker-1";
const INPUT_ECHO: &str = "dove-input-2";
const BYE: &str = "dove-bye";

/// Input whose effect shows up as [`INPUT_ECHO`].
fn input_line() -> &'static [u8] {
    // cmd echoes the typed line (with the caret) and then runs it.
    if cfg!(windows) { b"echo dove-in^put-2\r" } else { b"dove-input-2\n" }
}

fn exit3_spec() -> SpawnSpec {
    if cfg!(windows) { spec("cmd.exe", &["/c", "echo dove-bye& exit 3"]) } else { spec("sh", &["-c", "echo dove-bye; exit 3"]) }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// What a terminal shows of `out`: everything but OSC sequences (the window
/// title). How ConPTY lays the text out (line breaks or cursor moves) varies
/// by Windows version, so the markers are matched without their line ending.
fn shown(out: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(out.len());
    let mut rest = out;
    while let Some(at) = find(rest, b"\x1b]") {
        text.extend_from_slice(&rest[..at]);
        // Ends at BEL or ST (`ESC \`), the only escape inside an OSC.
        let osc = &rest[at + 2..];
        rest = match osc.iter().position(|&b| b == 0x07 || b == 0x1b) {
            Some(end) => {
                let terminator = if osc[end] == 0x07 { 1 } else { 2 };
                osc.get(end + terminator..).unwrap_or_default()
            }
            // Unterminated: the rest of the title is still to come.
            None => &[],
        };
    }
    text.extend_from_slice(rest);
    text
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    find(haystack, needle).is_some()
}

fn shows(out: &[u8], needle: &str) -> bool {
    contains(&shown(out), needle.as_bytes())
}

/// Collects output until `done` holds for everything collected so far.
fn read_until(events: &Receiver<AttachEvent>, what: &str, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = Instant::now() + WAIT;
    let mut out = Vec::new();
    while !done(&out) {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(AttachEvent::Output(bytes)) => out.extend_from_slice(&bytes),
            Ok(other) => panic!("{other:?} while waiting for {what}; output: {:?}", String::from_utf8_lossy(&out)),
            Err(err) => panic!("{err:?} waiting for {what}; output: {:?}", String::from_utf8_lossy(&out)),
        }
    }
    out
}

fn read_until_text(events: &Receiver<AttachEvent>, needle: &str) -> Vec<u8> {
    read_until(events, needle, |out| shows(out, needle))
}

/// Skips output until `want` arrives.
fn expect_event(events: &Receiver<AttachEvent>, want: &AttachEvent) {
    let deadline = Instant::now() + WAIT;
    loop {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) if &event == want => return,
            Ok(AttachEvent::Output(_)) => {}
            Ok(other) => panic!("got {other:?}, expected {want:?}"),
            Err(RecvTimeoutError::Timeout) => panic!("timed out waiting for {want:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("events ended before {want:?}"),
        }
    }
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn session_survives_detach_and_replays() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    assert_eq!(client.daemon_info().pid, std::process::id());
    assert_eq!(client.daemon_info().version, PROTOCOL_VERSION);

    let id = client.create(&shell_spec()).unwrap();
    let listed = client.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].title, "shell");
    assert!(!listed[0].attached);
    assert_eq!(listed[0].detached_ms, None);

    let first = client.attach(id, 80, 24).unwrap();
    assert_eq!(first.offline, None);
    assert!(first.info.attached);
    read_until_text(&first.events, MARKER);
    first.link.write(input_line()).unwrap();
    read_until_text(&first.events, INPUT_ECHO);

    first.link.resize(100, 30).unwrap();
    #[cfg(windows)]
    {
        // ConPTY reports the new size to console programs.
        first.link.write(b"mode con\r").unwrap();
        read_until(&first.events, "mode con columns", |out| find(out, b"Columns:").is_some_and(|at| contains(&out[at..], b"100")));
    }

    first.link.detach();
    expect_event(&first.events, &AttachEvent::Closed);
    drop(first);
    wait_for("the detach", || !client.list().unwrap()[0].attached);
    thread::sleep(Duration::from_millis(200));
    let listed = client.list().unwrap();
    assert!(listed[0].detached_ms.is_some());
    assert!(listed[0].scrollback_bytes > 0);
    assert_eq!(listed[0].exit_code, None);

    let second = client.attach(id, 100, 30).unwrap();
    let offline = second.offline.expect("offline since the detach");
    assert!(offline >= Duration::from_millis(150), "offline {offline:?}");
    assert!(second.info.attached);
    assert_eq!(second.info.detached_ms, None);
    assert!(second.replay_len > 0);
    match second.events.recv_timeout(WAIT).unwrap() {
        AttachEvent::Output(replay) => {
            assert_eq!(replay.len(), second.replay_len);
            assert!(shows(&replay, MARKER));
            assert!(shows(&replay, INPUT_ECHO));
        }
        other => panic!("expected the replay first, got {other:?}"),
    }
    // Still live after the reattach.
    second.link.write(input_line()).unwrap();
    read_until_text(&second.events, INPUT_ECHO);

    client.kill(id).unwrap();
    expect_event(&second.events, &AttachEvent::Closed);
    assert!(client.list().unwrap().is_empty());
    assert_eq!(client.kill(id).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert_eq!(client.attach(id, 80, 24).err().unwrap().kind(), io::ErrorKind::NotFound);

    server.shutdown();
    assert!(!state_path(&dir.0).exists());
}

#[test]
fn exit_code_is_reported_and_replayed() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    let id = client.create(&exit3_spec()).unwrap();

    // Whether this attach lands before or after the exit, it ends the same.
    let first = client.attach(id, 80, 24).unwrap();
    let mut out = Vec::new();
    loop {
        match first.events.recv_timeout(WAIT).unwrap() {
            AttachEvent::Output(bytes) => out.extend_from_slice(&bytes),
            AttachEvent::Exited(code) => {
                assert_eq!(code, 3);
                break;
            }
            AttachEvent::Closed => panic!("closed before the exit"),
        }
    }
    assert!(shows(&out, BYE), "output: {:?}", String::from_utf8_lossy(&out));
    drop(first);

    wait_for("the detach", || !client.list().unwrap()[0].attached);
    let listed = client.list().unwrap();
    assert_eq!(listed[0].exit_code, Some(3));

    let again = client.attach(id, 80, 24).unwrap();
    assert_eq!(again.info.exit_code, Some(3));
    match again.events.recv_timeout(WAIT).unwrap() {
        AttachEvent::Output(replay) => assert!(shows(&replay, BYE)),
        other => panic!("expected the replay first, got {other:?}"),
    }
    assert_eq!(again.events.recv_timeout(WAIT).unwrap(), AttachEvent::Exited(3));
    // Input and resizes to an exited session are harmless.
    again.link.write(b"ignored\r").unwrap();
    again.link.resize(90, 20).unwrap();

    client.kill(id).unwrap();
    expect_event(&again.events, &AttachEvent::Closed);
    server.shutdown();
}

#[test]
fn newer_attach_steals_the_session() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    let id = client.create(&shell_spec()).unwrap();

    let first = client.attach(id, 80, 24).unwrap();
    read_until_text(&first.events, MARKER);
    let second = client.attach(id, 80, 24).unwrap();
    expect_event(&first.events, &AttachEvent::Closed);
    // A steal isn't time offline.
    assert_eq!(second.offline, None);
    read_until_text(&second.events, MARKER);
    second.link.write(input_line()).unwrap();
    read_until_text(&second.events, INPUT_ECHO);
    assert!(client.list().unwrap()[0].attached);

    server.shutdown();
    expect_event(&second.events, &AttachEvent::Closed);
}

#[test]
fn spawn_failure_is_an_error() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    let err = client.create(&spec("dove-no-such-program-7f3a", &[])).unwrap_err();
    assert!(err.to_string().contains("dove-no-such-program-7f3a"), "{err}");
    assert!(client.list().unwrap().is_empty());
    server.shutdown();
}

#[test]
fn bad_token_is_rejected() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let state = read_state(&dir.0).unwrap();
    assert_eq!(state.token.len(), 64);
    assert_eq!(state.pid, std::process::id());

    let stream = std::net::TcpStream::connect(("127.0.0.1", state.port)).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let hello = ClientMsg::Hello { token: "0".repeat(64), version: PROTOCOL_VERSION, build: super::build_of(&dir.0) };
    write_control(&mut &stream, &hello).unwrap();
    let Some(Frame::Control(json)) = read_frame(&mut &stream).unwrap() else { panic!("expected a reply") };
    let reply: ServerMsg = super::protocol::parse_control(&json).unwrap();
    assert!(matches!(reply, ServerMsg::Error { code: ErrorCode::PermissionDenied, .. }), "{reply:?}");
    // And the daemon hangs up.
    assert!(matches!(read_frame(&mut &stream), Ok(None) | Err(_)));

    // The same through the client, with a tampered state file.
    let tampered = StateFile { token: "f".repeat(64), ..state };
    write_state(&dir.0, &tampered).unwrap();
    assert_eq!(Client::connect(&dir.0).err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    server.shutdown();
}

/// The reply to a raw hello.
fn hello_reply(port: u16, token: &str, version: u32, build: &str) -> ServerMsg {
    let stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    write_control(&mut &stream, &ClientMsg::Hello { token: token.into(), version, build: build.into() }).unwrap();
    let Some(Frame::Control(json)) = read_frame(&mut &stream).unwrap() else { panic!("expected a reply") };
    super::protocol::parse_control(&json).unwrap()
}

#[test]
fn version_mismatch_is_unsupported() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    assert!(state_path(&dir.0).ends_with(format!("daemon-v{PROTOCOL_VERSION}.json")));
    let state = read_state(&dir.0).unwrap();
    let build = super::build_of(&dir.0);

    let reply = hello_reply(state.port, &state.token, PROTOCOL_VERSION + 1, &build);
    assert!(matches!(reply, ServerMsg::Error { code: ErrorCode::Unsupported, .. }), "{reply:?}");

    write_state(&dir.0, &StateFile { version: PROTOCOL_VERSION + 1, ..state }).unwrap();
    let err = Client::connect(&dir.0).err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    assert!(err.to_string().contains("protocol"), "{err}");
    server.shutdown();
}

#[test]
fn another_build_is_refused() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let state = read_state(&dir.0).unwrap();
    let build = super::build_of(&dir.0);
    let reply = hello_reply(state.port, &state.token, PROTOCOL_VERSION, &format!("{build}-other"));
    assert!(matches!(reply, ServerMsg::Error { code: ErrorCode::Unsupported, .. }), "{reply:?}");
    let client = Client::connect(&dir.0).unwrap();
    assert_eq!(client.daemon_info().build, build);
    server.shutdown();
}

#[test]
fn install_copies_once_per_build_and_clears_dead_builds() {
    let root = TempDir::new();
    let source = TempDir::new();
    let exe = source.0.join("dove-test.exe");
    std::fs::create_dir_all(&source.0).unwrap();
    std::fs::write(&exe, b"pretend exe").unwrap();
    // A dead build's dir (no daemon) and a dir that isn't a build.
    let dead = root.0.join("00000000deadbeef");
    std::fs::create_dir_all(&dead).unwrap();
    std::fs::create_dir_all(root.0.join("keep-me")).unwrap();

    let installed = super::install(&root.0, &exe).unwrap();
    assert_eq!(installed.build, super::build_id(&exe).unwrap());
    assert_eq!(installed.build.len(), 16);
    assert_eq!(installed.dir, root.0.join(&installed.build));
    assert_eq!(std::fs::read(&installed.exe).unwrap(), b"pretend exe");
    assert!(!dead.exists());
    assert!(root.0.join("keep-me").exists());
    assert_eq!(super::builds(&root.0), std::slice::from_ref(&installed.dir));
    // Again: same build, same copy.
    assert_eq!(super::install(&root.0, &exe).unwrap(), installed);

    // A rebuild is another build, in its own dir; the first one's daemon
    // isn't running, so its dir goes.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&exe, b"pretend exe, rebuilt").unwrap();
    let rebuilt = super::install(&root.0, &exe).unwrap();
    assert_ne!(rebuilt.build, installed.build);
    assert!(!installed.dir.exists());
}

#[test]
fn stale_state_file_does_not_block_spawning() {
    let dir = TempDir::new();
    // A daemon that died: its pid is gone and its port refuses.
    let mut exited = if cfg!(windows) {
        std::process::Command::new("cmd.exe").args(["/c", "exit"]).spawn().unwrap()
    } else {
        std::process::Command::new("true").spawn().unwrap()
    };
    exited.wait().unwrap();
    let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    write_state(
        &dir.0,
        &StateFile {
            port,
            token: "0".repeat(64),
            pid: exited.id(),
            version: PROTOCOL_VERSION,
            started_ms: 0,
            elevated: Some(dove_os::process::is_elevated()),
        },
    )
    .unwrap();
    let started = Instant::now();
    assert_eq!(Client::connect(&dir.0).err().unwrap().kind(), io::ErrorKind::ConnectionRefused);
    assert!(started.elapsed() < Duration::from_secs(1), "stale check took {:?}", started.elapsed());
    // connect_or_spawn goes on to spawn, which fails here only because the
    // exe doesn't exist.
    let err = Client::connect_or_spawn(&dir.0, std::path::Path::new("dove-no-such-exe-7f3a")).err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err}");
}

#[test]
fn connect_without_daemon_fails() {
    let dir = TempDir::new();
    assert_eq!(Client::connect(&dir.0).err().unwrap().kind(), io::ErrorKind::NotFound);
}

#[test]
fn only_a_dove_with_the_users_rights_uses_a_daemon() {
    // On Windows a dove running as administrator keeps its terminals itself.
    assert_eq!(usable_with(true, || true).err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    assert!(usable_with(true, || false).is_ok());
    // Elsewhere the rights aren't even looked up.
    assert!(usable_with(false, || panic!("looked up the rights off Windows")).is_ok());

    // A daemon is used only with the rights it records matching the dove's.
    for windows in [true, false] {
        assert!(same_rights(Some(false), false, windows));
        assert!(same_rights(Some(true), true, windows));
        assert!(!same_rights(Some(true), false, windows));
        assert!(!same_rights(Some(false), true, windows));
    }
    // One from before daemons recorded it: not on Windows, as before elsewhere.
    assert!(!same_rights(None, false, true));
    assert!(same_rights(None, false, false));
}

#[test]
fn a_daemon_with_other_rights_is_not_used() {
    let dir = TempDir::new();
    let server = ServerHandle::start(&dir.0).unwrap();
    let state = read_state(&dir.0).unwrap();
    let ours = dove_os::process::is_elevated();
    assert_eq!(state.elevated, Some(ours));
    Client::connect(&dir.0).unwrap();

    write_state(&dir.0, &StateFile { elevated: Some(!ours), ..state }).unwrap();
    let err = Client::connect(&dir.0).err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err}");
    assert!(err.to_string().contains("rights"), "{err}");

    // A state file written before daemons recorded their rights.
    let mut json: serde_json::Value = serde_json::to_value(read_state(&dir.0).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("elevated");
    std::fs::write(state_path(&dir.0), serde_json::to_vec(&json).unwrap()).unwrap();
    assert_eq!(read_state(&dir.0).unwrap().elevated, None);
    let legacy = Client::connect(&dir.0);
    if cfg!(windows) {
        assert_eq!(legacy.err().unwrap().kind(), io::ErrorKind::PermissionDenied);
    } else {
        legacy.unwrap();
    }
    server.shutdown();
}

#[test]
fn a_daemon_whose_shells_all_exited_stops_once_idle() {
    let dir = TempDir::new();
    let server = ServerHandle::start_with(&dir.0, Duration::from_millis(200)).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    client.create(&exit3_spec()).unwrap();
    wait_for("the shell's exit", || client.list().unwrap()[0].exit_code == Some(3));
    drop(client);
    let stopping = thread::spawn(move || server.finish());
    wait_for("the daemon to stop", || stopping.is_finished());
    assert!(!state_path(&dir.0).exists());
}

#[test]
fn a_running_shell_keeps_the_daemon() {
    let dir = TempDir::new();
    let server = ServerHandle::start_with(&dir.0, Duration::from_millis(200)).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    let id = client.create(&shell_spec()).unwrap();
    drop(client);
    // Several idle checks, each well past the timeout.
    thread::sleep(Duration::from_millis(2500));
    let mut client = Client::connect(&dir.0).unwrap();
    assert_eq!(client.list().unwrap()[0].id, id);
    server.shutdown();
}

#[test]
fn a_running_daemon_of_another_protocol_keeps_its_dir() {
    let root = TempDir::new();
    let source = TempDir::new();
    let exe = source.0.join("dove-test.exe");
    std::fs::create_dir_all(&source.0).unwrap();
    std::fs::write(&exe, b"pretend exe").unwrap();
    // Its state file is named after its own protocol version; the pid is
    // this test's, which runs.
    let older = root.0.join("00000000000000aa");
    std::fs::create_dir_all(&older).unwrap();
    let state = format!(r#"{{"port":1,"token":"t","pid":{},"version":0}}"#, std::process::id());
    std::fs::write(older.join(format!("daemon-v{}.json", PROTOCOL_VERSION + 1)), state).unwrap();
    assert!(daemon_alive(&older));
    super::install(&root.0, &exe).unwrap();
    assert!(older.exists());
    // Other files there aren't state files.
    let gone = root.0.join("00000000000000bb");
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(gone.join("daemon-v.json.1.tmp"), format!(r#"{{"pid":{}}}"#, std::process::id())).unwrap();
    assert!(!daemon_alive(&gone));
}

#[test]
fn abandoned_detached_session_is_reaped_after_ttl() {
    let dir = TempDir::new();
    let server = ServerHandle::start_with_timeouts(&dir.0, Duration::from_millis(200), Duration::from_millis(600)).unwrap();
    let mut client = Client::connect(&dir.0).unwrap();
    let _id = client.create(&shell_spec()).unwrap();
    // Disconnect without killing the shell so it becomes detached and idle.
    drop(client);
    // After the detached TTL + idle timeout, the session is reaped and the daemon exits cleanly.
    let stopping = thread::spawn(move || server.finish());
    wait_for("the abandoned detached session to be reaped and daemon to exit", || stopping.is_finished());
    assert!(!state_path(&dir.0).exists());
}
