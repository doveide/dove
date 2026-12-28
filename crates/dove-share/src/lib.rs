//! Live Share networking: a host's dove makes a link, teammates' doves join
//! with it, the host approves each one, and then any dove can send JSON
//! payloads to one teammate or to everyone. Doves connect peer to peer over
//! iroh (QUIC with hole punching and an encrypted relay fallback).
//!
//! The topology is a star: guests connect to the host only, and the host
//! forwards what guests send each other, stamping who sent it. The API is
//! synchronous; what happens arrives on [`Session::events`]. The networking
//! runs on a small Tokio runtime of its own, so callers never need Tokio.

mod frame;
mod guest;
mod host;
mod net;
#[cfg(test)]
mod tests;

#[cfg(fuzzing)]
pub use frame::fuzz;

use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::str::FromStr as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use iroh::SecretKey;
use iroh_tickets::endpoint::EndpointTicket;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

/// The Live Share protocol version; a guest on another version is turned away.
pub const PROTOCOL: u32 = 1;
/// The QUIC application protocol Live Share connections use.
pub const ALPN: &[u8] = b"dove/live-share/1";

const LINK_PREFIX: &str = "dove://join/";

/// This dove's key pair; its public half is the [`PeerId`] teammates see.
pub struct Identity {
    key: SecretKey,
}

impl Identity {
    /// Reads the key saved at `path`, or makes one and saves it there
    /// (creating the folders it needs).
    pub fn load_or_create(path: &Path) -> Result<Identity> {
        if let Some(identity) = read_key(path)? {
            return Ok(identity);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("couldn't create {}", parent.display()))?;
        }
        let identity = Identity::generate();
        match write_key(path, &identity.key.to_bytes()) {
            Ok(()) => Ok(identity),
            // Another dove saved one first: use that one.
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                read_key(path)?.with_context(|| format!("{} vanished while it was being read", path.display()))
            }
            Err(err) => Err(err).with_context(|| format!("couldn't save the Live Share key to {}", path.display())),
        }
    }

    /// A fresh identity that isn't saved anywhere.
    pub fn generate() -> Identity {
        Identity { key: SecretKey::generate() }
    }

    pub fn id(&self) -> PeerId {
        PeerId::of(self.key.public())
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Identity").field(&self.id()).finish()
    }
}

/// The key saved at `path`, or `None` when there's none.
fn read_key(path: &Path) -> Result<Option<Identity>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes: [u8; 32] =
                bytes.as_slice().try_into().map_err(|_| anyhow!("{} isn't a Live Share key (it should be 32 bytes)", path.display()))?;
            Ok(Some(Identity { key: SecretKey::from_bytes(&bytes) }))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("couldn't read {}", path.display())),
    }
}

/// Saves a new key at `path` all at once: it's written to a file of its own
/// and then linked into place, so whoever reads `path` sees a whole key, and a
/// key someone else saved first stays (`AlreadyExists`).
fn write_key(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let temp = std::path::PathBuf::from(temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    dove_os::paths::owner_only(&mut options);
    let written = options.open(&temp).and_then(|mut file| file.write_all(bytes));
    let linked = written.and_then(|()| std::fs::hard_link(&temp, path));
    let _ = std::fs::remove_file(&temp);
    linked
}

/// A dove's identity on the network: its public key in hex.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PeerId(String);

impl PeerId {
    fn of(key: iroh::PublicKey) -> PeerId {
        PeerId(key.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first eight characters as `ab12-cd34`, for a person to compare
    /// (an approval prompt shows it; the joining dove shows its own).
    pub fn short(&self) -> String {
        let head: String = self.0.chars().take(8).collect();
        match head.char_indices().nth(4) {
            Some((split, _)) => format!("{}-{}", &head[..split], &head[split..]),
            None => head,
        }
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for PeerId {
    fn from(id: String) -> PeerId {
        PeerId(id)
    }
}

impl From<&str> for PeerId {
    fn from(id: &str) -> PeerId {
        PeerId(id.to_owned())
    }
}

/// Who a dove is: its id, the person's name and the dove version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: PeerId,
    pub name: String,
    pub version: String,
}

/// How doves find each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// Anywhere: n0's relays, address lookup, hole punching and port mapping.
    Public,
    /// Direct addresses only, no relays: a LAN or VPN (and tests on localhost).
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

/// What happens in a session, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum ShareEvent {
    /// Host: someone asks to join; answer with [`Session::admit`].
    JoinRequest(PeerInfo),
    /// Guest: the host let us in. Comes again after a reconnect, with
    /// everyone in the session now (resend what teammates should have).
    Admitted {
        host: PeerInfo,
        peers: Vec<PeerInfo>,
    },
    /// Guest: the host turned us away; the session is over.
    Denied(String),
    /// Someone is in the session. May repeat for a peer that reconnected
    /// (treat it as an update and resend what they should have).
    PeerJoined(PeerInfo),
    /// Someone left. On the host it also ends a [`ShareEvent::JoinRequest`]
    /// that went away unanswered.
    PeerLeft {
        peer: PeerId,
        reason: String,
    },
    Payload {
        from: PeerId,
        payload: Value,
    },
    /// A ping's round trip to a peer, and whether the path is direct
    /// (otherwise relayed).
    Link {
        peer: PeerId,
        rtt_ms: u64,
        direct: bool,
    },
    /// The session is over for this dove; no events follow.
    Ended(String),
}

/// A Live Share session, as host or guest. Clones share it; dropping the
/// last one ends it.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

struct Inner {
    role: Role,
    me: PeerInfo,
    link: Option<String>,
    api: mpsc::UnboundedSender<Api>,
    events: smol::channel::Receiver<ShareEvent>,
    /// Closed once the session actor finishes sending `Frame::Bye` and closing
    /// its endpoint.
    ended: smol::channel::Receiver<()>,
    peers: Peers,
}

pub(crate) enum Api {
    Admit(PeerId, bool),
    Remove(PeerId),
    Send {
        to: Option<PeerId>,
        payload: Value,
        bulk: bool,
    },
    /// Pre-serialized JSON payload bytes, sent without a `Value` DOM pass.
    SendRaw {
        to: Option<PeerId>,
        payload_json: Arc<[u8]>,
        bulk: bool,
    },
    End,
    /// Drop the connection without a goodbye, as a network failure would.
    #[cfg(test)]
    Drop,
}

/// The peers list the session task keeps for [`Session::peers`].
#[derive(Clone, Default)]
pub(crate) struct Peers(Arc<Mutex<Vec<PeerInfo>>>);

impl Peers {
    fn lock(&self) -> MutexGuard<'_, Vec<PeerInfo>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn set(&self, peers: Vec<PeerInfo>) {
        *self.lock() = peers;
    }
}

impl Session {
    /// Starts a session this dove hosts: binds and waits for guests.
    pub fn host(identity: &Identity, me: PeerInfo, network: Network) -> Result<Session> {
        let me = PeerInfo { id: identity.id(), ..me };
        let runtime = &*net::RUNTIME;
        let endpoint = runtime.block_on(net::bind(identity, network, true))?;
        let ticket = runtime.block_on(net::ticket(&endpoint, network));
        let (api, api_rx) = mpsc::unbounded_channel();
        let (events_tx, events) = smol::channel::unbounded();
        let (ended_tx, ended) = smol::channel::bounded(1);
        let peers = Peers::default();
        let host = host::Host::new(endpoint, me.clone(), events_tx, peers.clone());
        runtime.spawn(async move {
            let _ended = ended_tx;
            host.run(api_rx).await;
        });
        Ok(Session {
            inner: Arc::new(Inner { role: Role::Host, me, link: Some(format!("{LINK_PREFIX}{ticket}")), api, events, ended, peers }),
        })
    }

    /// Joins the session behind `link` (anything [`parse_link`] accepts).
    /// Returns at once; [`ShareEvent::Admitted`] or [`ShareEvent::Denied`]
    /// (or [`ShareEvent::Ended`] when the host can't be reached) follows.
    pub fn join(identity: &Identity, link: &str, me: PeerInfo, network: Network) -> Result<Session> {
        Self::join_inner(identity, link, me, network, guest::GuestTimeouts::default())
    }

    #[cfg(test)]
    pub(crate) fn join_with_timeouts(
        identity: &Identity,
        link: &str,
        me: PeerInfo,
        network: Network,
        timeouts: guest::GuestTimeouts,
    ) -> Result<Session> {
        Self::join_inner(identity, link, me, network, timeouts)
    }

    fn join_inner(identity: &Identity, link: &str, me: PeerInfo, network: Network, timeouts: guest::GuestTimeouts) -> Result<Session> {
        let ticket = parse_link(link).context("that isn't a Live Share link")?;
        let ticket = EndpointTicket::from_str(&ticket).context("that isn't a Live Share link")?;
        let addr = iroh::EndpointAddr::from(ticket);
        if addr.id == identity.key.public() {
            anyhow::bail!("that's the link to your own session");
        }
        let me = PeerInfo { id: identity.id(), ..me };
        let runtime = &*net::RUNTIME;
        let endpoint = runtime.block_on(net::bind(identity, network, false))?;
        let (api, api_rx) = mpsc::unbounded_channel();
        let (events_tx, events) = smol::channel::unbounded();
        let (ended_tx, ended) = smol::channel::bounded(1);
        let peers = Peers::default();
        let guest = guest::Guest::new(endpoint, addr, me.clone(), events_tx, peers.clone(), timeouts);
        runtime.spawn(async move {
            let _ended = ended_tx;
            guest.run(api_rx).await;
        });
        Ok(Session { inner: Arc::new(Inner { role: Role::Guest, me, link: None, api, events, ended, peers }) })
    }

    pub fn role(&self) -> Role {
        self.inner.role
    }

    pub fn me(&self) -> &PeerInfo {
        &self.inner.me
    }

    /// Host: the link teammates join with (`dove://join/<ticket>`).
    pub fn link(&self) -> Option<String> {
        self.inner.link.clone()
    }

    /// The session's events. Meant for one consumer: clones share the queue.
    pub fn events(&self) -> smol::channel::Receiver<ShareEvent> {
        self.inner.events.clone()
    }

    /// Host: lets a [`ShareEvent::JoinRequest`] in, or turns it away.
    pub fn admit(&self, peer: &PeerId, allow: bool) {
        self.api(Api::Admit(peer.clone(), allow));
    }

    /// Host: removes a guest from the session.
    pub fn remove(&self, peer: &PeerId) {
        self.api(Api::Remove(peer.clone()));
    }

    /// Sends a payload (up to 32 MiB) to one peer or (`None`) everyone else.
    /// A sender's payloads arrive in order, and are backlogged briefly while
    /// disconnected. Doesn't block.
    pub fn send(&self, to: Option<&PeerId>, payload: Value) {
        self.api(Api::Send { to: to.cloned(), payload, bulk: false });
    }

    /// Sends a large payload (up to 32 MiB) on a stream of its own, so it
    /// doesn't hold up small ones; it may arrive before payloads sent
    /// earlier. Doesn't block.
    pub fn send_bulk(&self, to: Option<&PeerId>, payload: Value) {
        self.api(Api::Send { to: to.cloned(), payload, bulk: true });
    }

    /// Like [`Self::send_bulk`], taking already-serialized JSON bytes so
    /// callers can encode large payloads once and reuse the buffer across
    /// broadcasts and resends without rebuilding a `serde_json::Value` DOM.
    pub fn send_bulk_raw(&self, to: Option<&PeerId>, payload_json: Arc<[u8]>) {
        self.api(Api::SendRaw { to: to.cloned(), payload_json, bulk: true });
    }

    /// Everyone else in the session (a guest's list starts with the host).
    pub fn peers(&self) -> Vec<PeerInfo> {
        self.inner.peers.lock().clone()
    }

    /// Host: ends the session for everyone. Guest: leaves it.
    pub fn end(&self) {
        self.api(Api::End);
    }

    /// Ends the session (`Frame::Bye` to every connected peer) and waits up to
    /// `timeout` for goodbye frames to flush and the endpoint to close.
    /// Returns `true` if shutdown finished before `timeout` elapsed.
    pub async fn end_and_wait(&self, timeout: Duration) -> bool {
        self.end();
        let ended = self.inner.ended.clone();
        smol::future::or(
            async move {
                let _ = ended.recv().await;
                true
            },
            async move {
                smol::Timer::after(timeout).await;
                false
            },
        )
        .await
    }

    #[cfg(test)]
    pub(crate) fn drop_connection(&self) {
        self.api(Api::Drop);
    }

    fn api(&self, api: Api) {
        // A closed queue means the session is over; there's nothing to do.
        let _ = self.inner.api.send(api);
    }
}

/// The ticket in a pasted text: a `dove://join/<ticket>` link, a URL ending
/// in the ticket, or the bare ticket.
pub fn parse_link(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let word = word.split(['?', '#']).next().unwrap_or(word);
        let ticket = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
        EndpointTicket::from_str(&ticket).is_ok().then_some(ticket)
    })
}
