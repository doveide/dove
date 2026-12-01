//! Opening SFTP connections: russh straight to the host when nothing sits in
//! between, else the system OpenSSH as `ssh -s <alias> sftp`.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{self, Algorithm, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

use super::{Transport, lock};
use crate::ssh_config::{SshConfig, SshHost};

/// For the TCP connection, as `ConnectTimeout=10` for the fallback.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For the whole direct attempt, so a host that accepts TCP and then stalls
/// doesn't hold up the fallback for long.
const DIRECT_TIMEOUT: Duration = Duration::from_secs(20);
/// For the SFTP handshake over `ssh`, which includes ssh connecting (maybe
/// through jump hosts).
const OPENSSH_HANDSHAKE_SECS: u64 = 30;
/// For each SFTP request once connected (russh-sftp's default).
const REQUEST_TIMEOUT_SECS: u64 = 10;
/// The key files OpenSSH tries when the config names none (minus the kinds
/// russh can't use).
const DEFAULT_IDENTITIES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];
/// Where the Windows OpenSSH agent listens.
#[cfg(windows)]
const WINDOWS_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// An open SFTP session and what keeps it alive.
pub(crate) struct Connection {
    pub(crate) sftp: SftpSession,
    pub(crate) transport: Transport,
    /// The remote home, canonical.
    pub(crate) home: String,
    link: Link,
}

enum Link {
    Direct(Handle<HostKeyCheck>),
    /// Killed when dropped.
    OpenSsh(Mutex<Child>),
}

impl Connection {
    /// Whether the SSH session underneath is still up.
    pub(crate) fn is_alive(&self) -> bool {
        match &self.link {
            Link::Direct(handle) => !handle.is_closed(),
            Link::OpenSsh(child) => matches!(lock(child).try_wait(), Ok(None)),
        }
    }

    pub(crate) async fn close(&self) {
        let _ = self.sftp.close().await;
        match &self.link {
            Link::Direct(handle) => {
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "en").await;
            }
            Link::OpenSsh(child) => {
                let _ = lock(child).start_kill();
            }
        }
    }
}

/// Connect to `alias` from `~/.ssh/config`: directly when the config allows
/// it, else (or when that fails) through `ssh`. The error is a message for
/// the user.
pub(crate) async fn connect_alias(alias: String) -> Result<Connection, String> {
    let host = SshConfig::load_default().resolve(&alias);
    if host.is_direct()
        && let Some(options) = DirectOptions::for_host(&host)
    {
        let direct = match connect_direct(&host, &options).await {
            Ok(connection) => return Ok(connection),
            Err(error) => error,
        };
        log::info!("sftp: direct connection to {alias} failed ({}); trying ssh", direct.message);
        return connect_openssh(&alias).await.map_err(|fallback| {
            // ssh's "Host key verification failed." says less than ours, and
            // without ssh ours is all there is.
            if direct.host_key || fallback.missing { direct.message } else { fallback.message }
        });
    }
    connect_openssh(&alias).await.map_err(|error| error.message)
}

/// How to authenticate a direct connection.
#[derive(Clone)]
pub(crate) struct DirectOptions {
    pub(crate) user: String,
    pub(crate) known_hosts: PathBuf,
    /// The agent's socket or pipe; `None` for no agent.
    pub(crate) agent: Option<String>,
    /// Key files, tried after the agent's keys.
    pub(crate) identity_files: Vec<PathBuf>,
    /// Only offer the agent keys that match `identity_files`.
    pub(crate) identities_only: bool,
}

impl DirectOptions {
    /// What OpenSSH would use for `host`; `None` without a home directory
    /// (no known_hosts to check against) or a user name.
    fn for_host(host: &SshHost) -> Option<Self> {
        let home = dove_home::home_dir()?;
        let ssh_dir = home.join(".ssh");
        let user = host.user.clone().or_else(local_user)?;
        let identity_files = if host.identity_files.is_empty() {
            DEFAULT_IDENTITIES.iter().map(|name| ssh_dir.join(name)).collect()
        } else {
            host.identity_files.clone()
        };
        Some(Self {
            user,
            known_hosts: ssh_dir.join("known_hosts"),
            agent: agent_path(host.identity_agent.as_deref(), &home),
            identity_files,
            identities_only: host.identities_only,
        })
    }
}

fn local_user() -> Option<String> {
    ["USER", "USERNAME"].iter().find_map(|name| env_var(name))
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The agent to ask, from `IdentityAgent` (a path, `none`, `SSH_AUTH_SOCK`
/// or `$VAR`) or the environment.
pub(super) fn agent_path(identity_agent: Option<&str>, home: &Path) -> Option<String> {
    match identity_agent {
        Some(agent) if agent.eq_ignore_ascii_case("none") => None,
        Some("SSH_AUTH_SOCK") => env_var("SSH_AUTH_SOCK"),
        Some(agent) if agent.starts_with('$') => {
            env_var(agent.trim_start_matches('$').trim_start_matches('{').trim_end_matches('}'))
        }
        Some(agent) => match agent.strip_prefix("~/") {
            Some(rest) => Some(home.join(rest).to_string_lossy().into_owned()),
            None => Some(agent.to_string()),
        },
        None => env_var("SSH_AUTH_SOCK").or_else(default_agent),
    }
}

#[cfg(windows)]
fn default_agent() -> Option<String> {
    Some(WINDOWS_AGENT_PIPE.to_string())
}

#[cfg(not(windows))]
fn default_agent() -> Option<String> {
    None
}

/// Why a direct connection failed.
pub(crate) struct DirectError {
    pub(crate) message: String,
    /// The host key is unknown or changed: no reason to believe `ssh` will
    /// do better, and our message is the clearer one.
    pub(crate) host_key: bool,
}

impl DirectError {
    fn new(message: String) -> Self {
        Self { message, host_key: false }
    }
}

/// Connect to `host` with russh, checking its key against
/// `options.known_hosts` and logging in with the agent's keys and the key
/// files in `options`.
pub(crate) async fn connect_direct(host: &SshHost, options: &DirectOptions) -> Result<Connection, DirectError> {
    match tokio::time::timeout(DIRECT_TIMEOUT, direct(host, options)).await {
        Ok(result) => result,
        Err(_) => Err(DirectError::new(format!("{} didn't finish logging in within {DIRECT_TIMEOUT:?}", host.alias))),
    }
}

async fn direct(host: &SshHost, options: &DirectOptions) -> Result<Connection, DirectError> {
    let alias = &host.alias;
    let address = format!("{}:{}", host.host_name, host.port);
    let stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect((host.host_name.as_str(), host.port)))
            .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(DirectError::new(format!("can't reach {alias} at {address}: {error}"))),
            Err(_) => {
                return Err(DirectError::new(format!(
                    "{alias} at {address} didn't answer within {}s",
                    CONNECT_TIMEOUT.as_secs()
                )));
            }
        };
    let _ = stream.set_nodelay(true);

    // Like OpenSSH, ask for a key type known_hosts has for this host, so a
    // known host isn't reported unknown for showing another of its keys.
    let known: Vec<PublicKey> = keys::known_hosts::known_host_keys_path(&host.host_name, host.port, &options.known_hosts)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, key)| key)
        .collect();
    let config = client::Config {
        preferred: russh::Preferred { key: Cow::Owned(host_key_order(&known)), ..Default::default() },
        // Notice dead connections (sleep, network change) so the next
        // operation reconnects instead of waiting on them.
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    };
    let check = HostKeyCheck {
        alias: alias.clone(),
        host: host.host_name.clone(),
        port: host.port,
        known_hosts: options.known_hosts.clone(),
    };
    let mut handle = client::connect_stream(Arc::new(config), stream, check).await.map_err(|error| match error {
        SshError::HostKey(message) => DirectError { message, host_key: true },
        SshError::Russh(error) => DirectError::new(format!("SSH handshake with {alias} failed: {error}")),
    })?;

    authenticate(&mut handle, alias, options).await?;

    let channel = handle
        .channel_open_session()
        .await
        .map_err(|error| DirectError::new(format!("{alias} refused a session: {error}")))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| DirectError::new(format!("{alias} refused SFTP: {error}")))?;
    let sftp = SftpSession::new_with_config(channel.into_stream(), sftp_config(REQUEST_TIMEOUT_SECS))
        .await
        .map_err(|error| DirectError::new(format!("{alias} didn't start SFTP: {error}")))?;
    let home = sftp
        .canonicalize(".")
        .await
        .map_err(|error| DirectError::new(format!("can't find the home directory on {alias}: {error}")))?;
    Ok(Connection { sftp, transport: Transport::Direct, home, link: Link::Direct(handle) })
}

fn sftp_config(request_timeout_secs: u64) -> russh_sftp::client::Config {
    russh_sftp::client::Config { request_timeout_secs, ..Default::default() }
}

/// russh's host key algorithms, the kinds in `known` first.
pub(super) fn host_key_order(known: &[PublicKey]) -> Vec<Algorithm> {
    let same_kind = |a: &Algorithm, b: &Algorithm| {
        a == b || (matches!(a, Algorithm::Rsa { .. }) && matches!(b, Algorithm::Rsa { .. }))
    };
    let mut order = russh::Preferred::DEFAULT.key.to_vec();
    // Stable: the known kinds keep their relative order, as do the rest.
    order.sort_by_key(|algorithm| !known.iter().any(|key| same_kind(&key.algorithm(), algorithm)));
    order
}

/// Accepts the server only with a key from known_hosts.
struct HostKeyCheck {
    alias: String,
    host: String,
    port: u16,
    known_hosts: PathBuf,
}

#[derive(Debug)]
enum SshError {
    Russh(russh::Error),
    /// A message for the user.
    HostKey(String),
}

impl From<russh::Error> for SshError {
    fn from(error: russh::Error) -> Self {
        Self::Russh(error)
    }
}

impl client::Handler for HostKeyCheck {
    type Error = SshError;

    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        let alias = &self.alias;
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            // Not asked for (no certificate algorithms are advertised).
            return Err(SshError::HostKey(format!("{alias} presented a host certificate instead of a key")));
        };
        match keys::check_known_hosts_path(&self.host, self.port, key, &self.known_hosts) {
            Ok(true) => Ok(true),
            Ok(false) => Err(SshError::HostKey(format!(
                "host key for {alias} is not in known_hosts; connect once with ssh in a terminal"
            ))),
            Err(keys::Error::KeyChanged { line }) => {
                let host = if self.port == 22 { self.host.clone() } else { format!("[{}]:{}", self.host, self.port) };
                Err(SshError::HostKey(format!(
                    "host key for {alias} has changed (known_hosts line {line} has another); if that's expected, \
                     remove the old one with `ssh-keygen -R {host}` and connect once with ssh in a terminal"
                )))
            }
            Err(error) => Err(SshError::HostKey(format!(
                "can't check the host key for {alias} against {}: {error}",
                self.known_hosts.display()
            ))),
        }
    }
}

type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin>>;

async fn connect_agent(path: &str) -> Result<Agent, keys::Error> {
    #[cfg(windows)]
    let agent = AgentClient::connect_named_pipe(path).await?;
    #[cfg(unix)]
    let agent = AgentClient::connect_uds(path).await?;
    Ok(agent.dynamic())
}

/// Log in as `options.user` with each agent key, then each unencrypted key
/// file, until the server accepts one.
async fn authenticate(handle: &mut Handle<HostKeyCheck>, alias: &str, options: &DirectOptions) -> Result<(), DirectError> {
    let user = options.user.as_str();
    let mut rsa_hash = None;
    // Keys offered so far, so a file holding an agent key isn't offered
    // again (servers count every attempt against MaxAuthTries).
    let mut offered: Vec<KeyData> = Vec::new();
    let mut agent_keys = 0;
    let mut files = Vec::new();

    let wanted: Option<Vec<KeyData>> = options
        .identities_only
        .then(|| options.identity_files.iter().filter_map(|path| public_key_of(path)).collect());
    if let Some(path) = &options.agent {
        match tokio::time::timeout(Duration::from_secs(2), connect_agent(path)).await {
            Ok(Ok(mut agent)) => match agent.request_identities().await {
                Ok(identities) => {
                    for identity in identities {
                        let key = identity.public_key().into_owned();
                        if wanted.as_ref().is_some_and(|wanted| !wanted.contains(key.key_data())) {
                            continue;
                        }
                        let hash = rsa_hash_for(handle, &key, &mut rsa_hash).await;
                        offered.push(key.key_data().clone());
                        agent_keys += 1;
                        let result = match identity {
                            AgentIdentity::PublicKey { key, .. } => {
                                handle.authenticate_publickey_with(user, key, hash, &mut agent).await
                            }
                            AgentIdentity::Certificate { certificate, .. } => {
                                handle.authenticate_certificate_with(user, certificate, hash, &mut agent).await
                            }
                        };
                        match result {
                            Ok(result) if result.success() => return Ok(()),
                            Ok(_) => {}
                            Err(error) => log::debug!("sftp: the agent didn't sign for {alias}: {error}"),
                        }
                    }
                }
                Err(error) => log::debug!("sftp: can't list the agent's keys at {path}: {error}"),
            },
            Ok(Err(error)) => log::debug!("sftp: no agent at {path}: {error}"),
            Err(_) => log::debug!("sftp: the agent at {path} didn't answer"),
        }
    }

    for path in &options.identity_files {
        let key = match keys::load_secret_key(path, None) {
            Ok(key) => key,
            // Encrypted keys need a passphrase dove can't ask for; the
            // agent (or the ssh fallback) covers them.
            Err(keys::Error::KeyIsEncrypted) => continue,
            Err(error) => {
                if path.exists() {
                    log::debug!("sftp: can't use key {}: {error}", path.display());
                }
                continue;
            }
        };
        if offered.contains(key.public_key().key_data()) {
            continue;
        }
        offered.push(key.public_key().key_data().clone());
        files.push(display_name(path));
        let hash = rsa_hash_for(handle, key.public_key(), &mut rsa_hash).await;
        match handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => {}
            Err(error) => return Err(DirectError::new(format!("logging in to {alias} failed: {error}"))),
        }
    }

    let message = if agent_keys == 0 && files.is_empty() {
        let candidates: Vec<String> = options.identity_files.iter().map(|path| display_name(path)).collect();
        format!(
            "no SSH key to log in to {alias} as {user}: none in an agent, and no unencrypted key among {}",
            candidates.join(", ")
        )
    } else {
        let mut sources = Vec::new();
        if agent_keys > 0 {
            sources.push(format!("{agent_keys} from the agent"));
        }
        sources.extend(files);
        format!("{alias} rejected every key for {user} ({})", sources.join(", "))
    };
    Err(DirectError::new(message))
}

/// The RSA signature hash the server takes (asked once), `None` for other
/// key types.
async fn rsa_hash_for(
    handle: &Handle<HostKeyCheck>,
    key: &PublicKey,
    cached: &mut Option<Option<HashAlg>>,
) -> Option<HashAlg> {
    if !matches!(key.algorithm(), Algorithm::Rsa { .. }) {
        return None;
    }
    if cached.is_none() {
        // `None` from the server (no `server-sig-algs`) means plain ssh-rsa.
        *cached = Some(handle.best_supported_rsa_hash().await.ok().flatten().flatten());
    }
    cached.flatten()
}

/// The public half of the key file at `path`: its `.pub`, else the private
/// key itself when unencrypted.
fn public_key_of(path: &Path) -> Option<KeyData> {
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    if let Ok(key) = keys::load_public_key(&public) {
        return Some(key.key_data().clone());
    }
    keys::load_secret_key(path, None).ok().map(|key| key.public_key().key_data().clone())
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The arguments for `ssh` to run the SFTP subsystem on `alias`, without
/// prompts (dove has no terminal to show them in).
pub(crate) fn openssh_args(alias: &str) -> [&str; 8] {
    ["-s", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--", alias, "sftp"]
}

/// Why the `ssh` fallback failed.
pub(crate) struct OpenSshError {
    pub(crate) message: String,
    /// `ssh` isn't installed.
    pub(crate) missing: bool,
}

impl OpenSshError {
    fn new(message: String) -> Self {
        Self { message, missing: false }
    }
}

/// Speak SFTP to `alias` through a `ssh -s <alias> sftp` child, so whatever
/// the system OpenSSH can reach (jump hosts, proxy commands, Tailscale SSH)
/// works.
pub(crate) async fn connect_openssh(alias: &str) -> Result<Connection, OpenSshError> {
    let mut command = Command::new("ssh");
    command
        .args(openssh_args(alias))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            OpenSshError { message: "OpenSSH's ssh isn't on PATH".to_string(), missing: true }
        } else {
            OpenSshError::new(format!("can't run ssh: {error}"))
        }
    })?;
    let (Some(stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(OpenSshError::new("ssh started without its pipes".to_string()));
    };
    // Keep ssh's last words for the error message, draining the pipe for as
    // long as ssh runs so it never blocks on a full one.
    let errors = tokio::spawn(async move {
        const KEEP: usize = 8 * 1024;
        let mut tail = Vec::new();
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
            tail.extend_from_slice(&buffer[..read]);
            if tail.len() > KEEP {
                tail.drain(..tail.len() - KEEP);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });

    let stream = tokio::io::join(stdout, stdin);
    let started = tokio::select! {
        session = SftpSession::new_with_config(stream, sftp_config(OPENSSH_HANDSHAKE_SECS)) => {
            session.map_err(|error| error.to_string())
        }
        status = child.wait() => Err(match status {
            Ok(status) => format!("ssh exited ({status})"),
            Err(error) => error.to_string(),
        }),
    };
    let started = match started {
        Ok(sftp) => match sftp.canonicalize(".").await {
            Ok(home) => Ok((sftp, home)),
            Err(error) => Err(format!("can't find the home directory: {error}")),
        },
        Err(error) => Err(error),
    };
    match started {
        Ok((sftp, home)) => {
            sftp.set_timeout(REQUEST_TIMEOUT_SECS);
            Ok(Connection { sftp, transport: Transport::OpenSsh, home, link: Link::OpenSsh(Mutex::new(child)) })
        }
        Err(reason) => {
            let _ = child.start_kill();
            let stderr = tokio::time::timeout(Duration::from_secs(2), errors).await.ok().and_then(Result::ok);
            let detail = stderr.as_deref().map(summarize_stderr).filter(|detail| !detail.is_empty()).unwrap_or(reason);
            Err(OpenSshError::new(format!("ssh {alias}: {detail}")))
        }
    }
}

/// ssh's last few lines of complaint, on one line.
fn summarize_stderr(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" ")
}
