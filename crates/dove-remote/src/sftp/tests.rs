//! Against an in-process russh server serving a temp directory over SFTP,
//! with generated keys and a known_hosts of the test's own.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};

use super::connect::{self, DirectOptions};
use super::*;
use crate::ssh_config::SshHost;

const TIMEOUT: Duration = Duration::from_secs(20);
/// The remote home, inside the served directory.
const HOME: &str = "/home/tester";

fn ed25519(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

/// A temp directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "dove-sftp-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An SSH server on 127.0.0.1 that lets in one client key and serves
/// `root` (with the home at `root/home/tester`).
struct TestServer {
    _runtime: tokio::runtime::Runtime,
    port: u16,
    host_key: PublicKey,
    root: TempDir,
    /// The client's side: key files and known_hosts.
    client: TempDir,
}

impl TestServer {
    fn start() -> Self {
        let root = TempDir::new();
        let home = root.0.join(HOME.trim_start_matches('/'));
        std::fs::create_dir_all(home.join("sub")).unwrap();
        std::fs::write(home.join("a.txt"), "hello").unwrap();
        std::fs::write(home.join("b.bin"), [0u8, 1, 2]).unwrap();

        let host_key = ed25519(1);
        let host_public = host_key.public_key().clone();
        let authorized = ed25519(2).public_key().key_data().clone();
        let config = Arc::new(russh::server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });

        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = root.0.clone();
        runtime.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let handler = SshSession {
                    root: served.clone(),
                    authorized: authorized.clone(),
                    channels: HashMap::new(),
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });

        let client = TempDir::new();
        let server = Self { _runtime: runtime, port, host_key: host_public, root, client };
        server.write_key("good", &ed25519(2));
        server.write_key("wrong", &ed25519(3));
        server.write_known_hosts(&server.host_key.clone());
        server
    }

    fn write_key(&self, name: &str, key: &PrivateKey) {
        std::fs::write(self.client.0.join(name), key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    }

    fn known_hosts(&self) -> PathBuf {
        self.client.0.join("known_hosts")
    }

    fn write_known_hosts(&self, key: &PublicKey) {
        let line = format!("[127.0.0.1]:{} {}\n", self.port, key.to_openssh().unwrap());
        std::fs::write(self.known_hosts(), line).unwrap();
    }

    fn host(&self) -> SshHost {
        SshHost {
            alias: "test-box".to_string(),
            host_name: "127.0.0.1".to_string(),
            user: Some("tester".to_string()),
            port: self.port,
            identity_files: Vec::new(),
            identities_only: false,
            identity_agent: Some("none".to_string()),
            proxy_jump: None,
            proxy_command: None,
        }
    }

    fn options(&self, key: &str) -> DirectOptions {
        DirectOptions {
            user: "tester".to_string(),
            known_hosts: self.known_hosts(),
            agent: None,
            identity_files: vec![self.client.0.join(key)],
            identities_only: false,
        }
    }

    /// A pool whose every alias is this server, logging in with `key`.
    fn pool(&self, key: &str) -> SftpPool {
        let host = self.host();
        let options = self.options(key);
        SftpPool::with_connector(Box::new(move |_alias| {
            let host = host.clone();
            let options = options.clone();
            Box::pin(async move { connect::connect_direct(&host, &options).await.map_err(|error| error.message) })
        }))
    }

    fn local(&self, remote: &str) -> PathBuf {
        self.root.0.join(remote.trim_start_matches('/'))
    }
}

struct SshSession {
    root: PathBuf,
    authorized: KeyData,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for SshSession {
    type Error = anyhow::Error;

    async fn auth_publickey(&mut self, _user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        Ok(if *key.public_key.key_data() == self.authorized { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.remove(&channel) {
            Some(stream) if name == "sftp" => {
                session.channel_success(channel)?;
                let fs = SftpFs { root: self.root.clone(), handles: HashMap::new(), next: 0 };
                russh_sftp::server::run(stream.into_stream(), fs).await;
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }
}

/// The served directory, as an SFTP server.
struct SftpFs {
    root: PathBuf,
    handles: HashMap<String, Open>,
    next: u32,
}

enum Open {
    Dir { path: PathBuf, listed: bool },
    File(std::fs::File),
}

/// `path` made absolute (relative to the home) and normalized.
fn normalize(path: &str) -> String {
    let absolute = if path.starts_with('/') { path.to_string() } else { format!("{HOME}/{path}") };
    let mut parts: Vec<&str> = Vec::new();
    for part in absolute.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn status(error: std::io::Error) -> StatusCode {
    match error.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Status {
    Status { id, status_code: StatusCode::Ok, error_message: "Ok".to_string(), language_tag: "en-US".to_string() }
}

impl SftpFs {
    fn local(&self, path: &str) -> PathBuf {
        self.root.join(normalize(path).trim_start_matches('/'))
    }

    fn insert(&mut self, open: Open) -> String {
        self.next += 1;
        let handle = format!("h{}", self.next);
        self.handles.insert(handle.clone(), open);
        handle
    }

    fn file(&mut self, handle: &str) -> Result<&mut std::fs::File, StatusCode> {
        match self.handles.get_mut(handle) {
            Some(Open::File(file)) => Ok(file),
            _ => Err(StatusCode::Failure),
        }
    }
}

impl russh_sftp::server::Handler for SftpFs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _extensions: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name { id, files: vec![File::dummy(normalize(&path))] })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let local = self.local(&path);
        if !local.is_dir() {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle { id, handle: self.insert(Open::Dir { path: local, listed: false }) })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let Some(Open::Dir { path, listed }) = self.handles.get_mut(&handle) else {
            return Err(StatusCode::Failure);
        };
        if *listed {
            return Err(StatusCode::Eof);
        }
        *listed = true;
        // Real servers list the dot entries too.
        let mut files = vec![
            File::new(".", FileAttributes::from(&std::fs::metadata(&*path).map_err(status)?)),
            File::new("..", FileAttributes::from(&std::fs::metadata(&*path).map_err(status)?)),
        ];
        for item in std::fs::read_dir(&*path).map_err(status)? {
            let item = item.map_err(status)?;
            let metadata = item.metadata().map_err(status)?;
            files.push(File::new(item.file_name().to_string_lossy(), FileAttributes::from(&metadata)));
        }
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let file = std::fs::OpenOptions::new()
            .read(flags.contains(OpenFlags::READ))
            .write(flags.contains(OpenFlags::WRITE))
            .create(flags.contains(OpenFlags::CREATE))
            .truncate(flags.contains(OpenFlags::TRUNCATE))
            .open(self.local(&filename))
            .map_err(status)?;
        Ok(Handle { id, handle: self.insert(Open::File(file)) })
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let file = self.file(&handle)?;
        file.seek(SeekFrom::Start(offset)).map_err(status)?;
        let mut data = Vec::new();
        file.take(len.into()).read_to_end(&mut data).map_err(status)?;
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    async fn write(&mut self, id: u32, handle: String, offset: u64, data: Vec<u8>) -> Result<Status, Self::Error> {
        let file = self.file(&handle)?;
        file.seek(SeekFrom::Start(offset)).map_err(status)?;
        file.write_all(&data).map_err(status)?;
        Ok(ok(id))
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let metadata = std::fs::metadata(self.local(&path)).map_err(status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let metadata = std::fs::symlink_metadata(self.local(&path)).map_err(status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let metadata = self.file(&handle)?.metadata().map_err(status)?;
        Ok(Attrs { id, attrs: FileAttributes::from(&metadata) })
    }
}

fn names(entries: &[RemoteEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.name.as_str()).collect()
}

#[test]
fn sftp_home_and_state() {
    let server = TestServer::start();
    let pool = server.pool("good");
    assert_eq!(pool.state("test-box"), ConnState::Idle);
    assert_eq!(pool.home("test-box", TIMEOUT).unwrap(), HOME);
    assert_eq!(pool.state("test-box"), ConnState::Ready { transport: Transport::Direct, home: HOME.to_string() });
}

#[test]
fn sftp_read_dir_lists_dirs_then_files_without_dot_entries() {
    let server = TestServer::start();
    let pool = server.pool("good");
    let entries = pool.read_dir("test-box", HOME, TIMEOUT).unwrap();
    assert_eq!(names(&entries), ["sub", "a.txt", "b.bin"]);
    assert!(entries[0].is_dir);
    assert!(!entries[1].is_dir);
    assert_eq!(entries[1].len, 5);
    assert_eq!(entries[2].len, 3);
    assert!(entries[1].modified.is_some());
    // Relative paths are relative to the home.
    assert_eq!(names(&pool.read_dir("test-box", ".", TIMEOUT).unwrap()), ["sub", "a.txt", "b.bin"]);
    assert!(pool.read_dir("test-box", "sub", TIMEOUT).unwrap().is_empty());
}

#[test]
fn sftp_write_then_read_roundtrip() {
    let server = TestServer::start();
    let pool = server.pool("good");
    let path = format!("{HOME}/sub/new.txt");
    pool.write("test-box", &path, b"first version, longer".to_vec(), TIMEOUT).unwrap();
    assert_eq!(pool.read("test-box", &path, TIMEOUT).unwrap(), b"first version, longer");
    // Overwriting truncates.
    pool.write("test-box", &path, b"second".to_vec(), TIMEOUT).unwrap();
    assert_eq!(pool.read("test-box", &path, TIMEOUT).unwrap(), b"second");
    assert_eq!(std::fs::read(server.local(&path)).unwrap(), b"second");
    // Bigger than one SFTP packet.
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    pool.write("test-box", "big.bin", big.clone(), TIMEOUT).unwrap();
    assert_eq!(pool.read("test-box", "big.bin", TIMEOUT).unwrap(), big);
}

#[test]
fn sftp_metadata() {
    let server = TestServer::start();
    let pool = server.pool("good");
    let file = pool.metadata("test-box", "a.txt", TIMEOUT).unwrap();
    assert_eq!((file.name.as_str(), file.is_dir, file.len), ("a.txt", false, 5));
    assert!(file.modified.is_some());
    let dir = pool.metadata("test-box", &format!("{HOME}/sub/"), TIMEOUT).unwrap();
    assert_eq!((dir.name.as_str(), dir.is_dir), ("sub", true));
    let missing = pool.metadata("test-box", "nope.txt", TIMEOUT).unwrap_err();
    assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    assert_eq!(pool.read("test-box", "nope.txt", TIMEOUT).unwrap_err().kind(), io::ErrorKind::NotFound);
}

#[test]
fn sftp_unknown_host_key_is_rejected() {
    let server = TestServer::start();
    std::fs::write(server.known_hosts(), "").unwrap();
    let pool = server.pool("good");
    let error = pool.home("test-box", TIMEOUT).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotConnected);
    assert_eq!(error.to_string(), "host key for test-box is not in known_hosts; connect once with ssh in a terminal");
    assert_eq!(pool.state("test-box"), ConnState::Failed(error.to_string()));
}

#[test]
fn sftp_changed_host_key_is_rejected() {
    let server = TestServer::start();
    server.write_known_hosts(ed25519(9).public_key());
    let pool = server.pool("good");
    let error = pool.home("test-box", TIMEOUT).unwrap_err().to_string();
    assert!(error.starts_with("host key for test-box has changed (known_hosts line 1"), "{error}");
    assert!(error.contains(&format!("ssh-keygen -R [127.0.0.1]:{}", server.port)), "{error}");
}

#[test]
fn sftp_wrong_key_is_rejected() {
    let server = TestServer::start();
    let pool = server.pool("wrong");
    let error = pool.home("test-box", TIMEOUT).unwrap_err();
    assert_eq!(error.to_string(), "test-box rejected every key for tester (wrong)");
}

#[test]
fn sftp_encrypted_keys_are_skipped() {
    // ssh-key's test key, encrypted with aes256-ctr.
    const ENCRYPTED: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABBKH96ujW
umB6/WnTNPjTeaAAAAEAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN
796jTiQfZfG1KaT0PtFDJ/XFSqtiAAAAoFzvbvyFMhAiwBOXF0mhUUacPUCMZXivG2up2c
hEnAw1b6BLRPyWbY5cC2n9ggD4ivJ1zSts6sBgjyiXQAReyrP35myYvT/OIB/NpwZM/xIJ
N7MHSUzlkX4adBrga3f7GS4uv4ChOoxC4XsE5HsxtGsq1X8jzqLlZTmOcxkcEneYQexrUc
bQP0o+gL5aKK8cQgiIlXeDbRjqhc4+h4EF6lY=
-----END OPENSSH PRIVATE KEY-----
";
    let server = TestServer::start();
    std::fs::write(server.client.0.join("locked"), ENCRYPTED).unwrap();
    let mut options = server.options("locked");
    options.identity_files.push(server.client.0.join("good"));
    let host = server.host();
    let pool = SftpPool::with_connector(Box::new(move |_alias| {
        let host = host.clone();
        let options = options.clone();
        Box::pin(async move { connect::connect_direct(&host, &options).await.map_err(|error| error.message) })
    }));
    assert_eq!(pool.home("test-box", TIMEOUT).unwrap(), HOME);

    let pool = server.pool("locked");
    let error = pool.home("test-box", TIMEOUT).unwrap_err().to_string();
    assert!(error.starts_with("no SSH key to log in to test-box"), "{error}");
}

#[test]
fn sftp_host_key_order_prefers_known_kinds() {
    let ecdsa = PublicKey::from_openssh(
        "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBHwf2HMM5TRXvo2SQJjsNkiDD5KqiiNjrGVv3UUh+mMT5RHxiRtOnlqvjhQtBq0VpmpCV/PwUdhOig4vkbqAcEc=",
    )
    .unwrap();
    let order = connect::host_key_order(&[ecdsa]);
    assert_eq!(order[0], Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 });
    assert_eq!(order[1], Algorithm::Ed25519);
    assert_eq!(order.len(), russh::Preferred::DEFAULT.key.len());
    assert_eq!(connect::host_key_order(&[]), russh::Preferred::DEFAULT.key.to_vec());
}

#[test]
fn sftp_no_usable_key() {
    let server = TestServer::start();
    let pool = server.pool("missing-key");
    let error = pool.home("test-box", TIMEOUT).unwrap_err();
    assert_eq!(
        error.to_string(),
        "no SSH key to log in to test-box as tester: none in an agent, and no unencrypted key among missing-key"
    );
}

#[test]
fn sftp_disconnect_then_reconnect_on_demand() {
    let server = TestServer::start();
    let pool = server.pool("good");
    pool.connect("test-box");
    assert_eq!(pool.home("test-box", TIMEOUT).unwrap(), HOME);
    pool.disconnect("test-box");
    assert_eq!(pool.state("test-box"), ConnState::Idle);
    assert_eq!(names(&pool.read_dir("test-box", HOME, TIMEOUT).unwrap()), ["sub", "a.txt", "b.bin"]);
    assert!(matches!(pool.state("test-box"), ConnState::Ready { .. }));
}

#[test]
fn sftp_dropped_connection_is_replaced_on_the_next_op() {
    let server = TestServer::start();
    let pool = server.pool("good");
    assert_eq!(pool.home("test-box", TIMEOUT).unwrap(), HOME);
    let current = || match &lock(&pool.shared.slot("test-box").state).phase {
        Phase::Ready(connection) => connection.clone(),
        _ => panic!("not connected"),
    };
    let dropped = current();
    // Close it underneath the pool, as a network drop would.
    pool.runtime.block_on(dropped.close());
    assert_eq!(pool.read("test-box", "a.txt", TIMEOUT).unwrap(), b"hello");
    assert!(!Arc::ptr_eq(&dropped, &current()));
}

#[test]
fn sftp_timeout_leaves_the_attempt_running() {
    let pool = SftpPool::with_connector(Box::new(|_alias| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            Err("gave up".to_string())
        })
    }));
    let error = pool.home("slow-box", Duration::from_millis(20)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(pool.state("slow-box"), ConnState::Connecting);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(pool.state("slow-box"), ConnState::Failed("gave up".to_string()));
}

#[test]
fn sftp_openssh_command_line() {
    assert_eq!(
        connect::openssh_args("build-box"),
        ["-s", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--", "build-box", "sftp"]
    );
}

#[test]
fn sftp_agent_path() {
    let home = Path::new("/home/me");
    assert_eq!(connect::agent_path(Some("none"), home), None);
    assert_eq!(connect::agent_path(Some("~/agent.sock"), home), Some(home.join("agent.sock").to_string_lossy().into_owned()));
    assert_eq!(connect::agent_path(Some(r"\\.\pipe\custom"), home).as_deref(), Some(r"\\.\pipe\custom"));
}

#[test]
fn sftp_remote_path_helpers() {
    assert_eq!(file_name("/home/me/notes.md"), "notes.md");
    assert_eq!(file_name("/home/me/"), "me");
    assert_eq!(file_name("/"), "/");
    assert_eq!(file_name("notes.md"), "notes.md");
    assert_eq!(join("/", "etc"), "/etc");
    assert_eq!(join("/home/me", "x"), "/home/me/x");
    assert_eq!(join("", "x"), "x");
}
