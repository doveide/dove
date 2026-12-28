//! The runtime, the endpoint, and the tasks that move frames on a connection.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use iroh::endpoint::{Connection, PortmapperConfig, RecvStream, SendStream, presets};
use iroh::{Endpoint, Watcher as _};
use iroh_tickets::endpoint::EndpointTicket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::frame::{self, BULK_CAP, Bytes, CONTROL_CAP, Frame};
use crate::{ALPN, Identity, Network, PeerId, PeerInfo, ShareEvent};

/// How often peers ping each other.
pub(crate) const PING_EVERY: Duration = Duration::from_secs(5);
/// How long a guest whose connection dropped keeps trying to get back.
pub(crate) const RECONNECT_WINDOW: Duration = Duration::from_secs(60);
/// How long a goodbye gets to reach the other side before the connection closes.
const GOODBYE_TIME: Duration = Duration::from_secs(2);
/// Maximum time a single inbound bulk stream may spend sending its frame.
const BULK_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes of ordered payloads kept for a peer while its connection is down.
const BACKLOG_CAP: usize = 8 << 20;
/// Bytes of user payload frames waiting to go out on a connection.
pub(crate) const CONTROL_QUEUE_CAP: usize = 16 << 20;
/// Bytes of protocol control frames (`PeerJoined`, `PeerLeft`, `Welcome`,
/// `Ping`, `Pong`, `Hello`) waiting on the priority lane. Separate from
/// [`CONTROL_QUEUE_CAP`] so payload bursts never drop membership state.
const PRIORITY_QUEUE_CAP: usize = 4 << 20;
/// Bytes of bulk payloads on their way out on a connection.
pub(crate) const BULK_QUEUE_CAP: usize = 64 << 20;

/// The runtime every session's networking runs on.
pub(crate) static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("dove-share")
        .enable_all()
        .build()
        .expect("couldn't start the Live Share runtime")
});

pub(crate) async fn bind(identity: &Identity, network: Network, accept: bool) -> Result<Endpoint> {
    let builder = match network {
        Network::Public => Endpoint::builder(presets::N0),
        Network::Local => Endpoint::builder(presets::Minimal).portmapper_config(PortmapperConfig::Disabled),
    };
    let builder = builder.secret_key(identity.key.clone());
    let builder = if accept { builder.alpns(vec![ALPN.to_vec()]) } else { builder };
    builder.bind().await.context("couldn't start Live Share networking")
}

/// The endpoint's ticket, once it knows how it can be reached: its home
/// relay (public), or its direct addresses (local). Doesn't wait long.
pub(crate) async fn ticket(endpoint: &Endpoint, network: Network) -> EndpointTicket {
    let reachable = async {
        match network {
            Network::Public => endpoint.online().await,
            Network::Local => {
                let mut addr = endpoint.watch_addr();
                while addr.get().ip_addrs().next().is_none() {
                    if addr.updated().await.is_err() {
                        return;
                    }
                }
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(5), reachable).await.is_err() {
        log::warn!("Live Share: the link may not work yet; this dove isn't reachable");
    }
    EndpointTicket::new(endpoint.addr())
}

/// Whether the connection's current path is direct rather than relayed.
pub(crate) fn is_direct(conn: &Connection) -> bool {
    conn.paths().iter().any(|path| path.is_selected() && path.is_ip())
}

/// What the connection tasks tell the session task.
pub(crate) enum Net {
    /// Host: someone said hello.
    Hello {
        conn: Connection,
        send: SendStream,
        recv: RecvStream,
        info: PeerInfo,
    },
    /// Guest: a connection attempt to the host worked.
    Connected {
        conn: Connection,
        send: SendStream,
        recv: RecvStream,
    },
    /// Guest: a connection attempt to the host failed.
    ConnectFailed(String),
    Frame {
        peer: PeerId,
        wire: u64,
        frame: Frame,
    },
    Bulk {
        peer: PeerId,
        wire: u64,
        frame: Frame,
    },
    /// Host bulk payload pre-scanned off the actor loop: `forwarded` is built
    /// directly from raw payload bytes without rebuilding a `Value` DOM, and
    /// `host_value` is parsed only when the host itself is a recipient.
    BulkPayload {
        peer: PeerId,
        wire: u64,
        to: Option<PeerId>,
        forwarded: Option<Bytes>,
        host_value: Option<serde_json::Value>,
    },
    /// The connection is gone.
    Gone {
        peer: PeerId,
        wire: u64,
        reason: String,
    },
}

/// One connection to a peer: its control stream's writer and reader, and
/// (once admitted) the acceptor of its bulk streams. What waits to go out is
/// capped, so a peer that stops reading can't make us hold more and more.
/// Protocol control frames travel on a priority lane ahead of user payloads.
pub(crate) struct Wire {
    pub(crate) id: u64,
    pub(crate) conn: Connection,
    peer: PeerId,
    priority_out: mpsc::UnboundedSender<PriorityOut>,
    payload_out: mpsc::UnboundedSender<PayloadOut>,
    bulk_out: mpsc::UnboundedSender<(Bytes, Held)>,
    priority: Budget,
    control: Budget,
    bulk: Budget,
    read_cap: Arc<AtomicUsize>,
    writer: JoinHandle<()>,
    tasks: Vec<JoinHandle<()>>,
}

enum PriorityOut {
    /// A protocol control frame, and its hold on the priority budget (none for
    /// final goodbye or denial frames).
    Frame(Bytes, Option<Held>),
    Close,
}

struct PayloadOut {
    bytes: Bytes,
    held: Held,
}

/// Maximum concurrent inbound bulk streams per peer.
const MAX_CONCURRENT_BULK: usize = 4;

impl Wire {
    pub(crate) fn new(
        id: u64,
        peer: PeerId,
        conn: Connection,
        send: SendStream,
        recv: RecvStream,
        net: &mpsc::UnboundedSender<Net>,
    ) -> Wire {
        let (priority_out, priority_rx) = mpsc::unbounded_channel();
        let (payload_out, payload_rx) = mpsc::unbounded_channel();
        let (bulk_out, bulk_rx) = mpsc::unbounded_channel();
        let read_cap = Arc::new(AtomicUsize::new(CONTROL_CAP));
        let writer = tokio::spawn(write(conn.clone(), send, priority_rx, payload_rx));
        let reader = tokio::spawn(read(peer.clone(), id, conn.clone(), recv, read_cap.clone(), net.clone()));
        let bulk_writer = tokio::spawn(write_bulk(conn.clone(), bulk_rx));
        Wire {
            id,
            conn,
            peer,
            priority_out,
            payload_out,
            bulk_out,
            priority: Budget::new(PRIORITY_QUEUE_CAP),
            control: Budget::new(CONTROL_QUEUE_CAP),
            bulk: Budget::new(BULK_QUEUE_CAP),
            read_cap,
            writer,
            tasks: vec![reader, bulk_writer],
        }
    }

    /// Raises the inbound control-stream frame cap from [`CONTROL_CAP`] to
    /// [`BULK_CAP`] once the peer is admitted, so large ordered `Session::send`
    /// payloads are accepted without opening unauthenticated peers to big reads.
    pub(crate) fn allow_large_frames(&self) {
        self.read_cap.store(BULK_CAP, Ordering::Release);
    }

    /// The same wire, holding at most `control` and `bulk` bytes for the
    /// peer instead of [`CONTROL_QUEUE_CAP`] and [`BULK_QUEUE_CAP`].
    #[cfg(test)]
    pub(crate) fn capped(mut self, control: usize, bulk: usize) -> Wire {
        self.control = Budget::new(control);
        self.bulk = Budget::new(bulk);
        self
    }

    /// Queues a user payload frame on the ordered control stream; `false` when
    /// it was dropped because too much is already waiting for the peer.
    pub(crate) fn send(&self, bytes: Bytes) -> bool {
        let Some(held) = self.control.hold(bytes.len(), &self.peer, "messages", true) else {
            return false;
        };
        self.payload_out.send(PayloadOut { bytes, held }).is_ok()
    }

    /// Queues a protocol control frame (`PeerJoined`, `PeerLeft`, `Welcome`,
    /// `Ping`, `Pong`, `Hello`) on the priority lane, separate from user
    /// payload backpressure. If a peer is so wedged that even the priority
    /// lane fills, closes the connection instead of silently dropping state.
    pub(crate) fn send_control(&self, bytes: Bytes) -> bool {
        let Some(held) = self.priority.hold(bytes.len(), &self.peer, "control frames", false) else {
            log::warn!(
                "Live Share: closing {} because its control queue filled ({} MiB unread)",
                self.peer.short(),
                self.priority.cap >> 20
            );
            self.conn.close(1u32.into(), b"control queue full");
            return false;
        };
        self.priority_out.send(PriorityOut::Frame(bytes, Some(held))).is_ok()
    }

    pub(crate) fn send_control_frame(&self, frame: &Frame) {
        if let Some(bytes) = frame::encode(frame) {
            self.send_control(bytes);
        }
    }

    /// Sends a frame on a uni-stream of its own; `false` when it was dropped
    /// because too much is already on its way to the peer.
    pub(crate) fn send_bulk(&self, bytes: Bytes) -> bool {
        let Some(held) = self.bulk.hold(bytes.len(), &self.peer, "large payloads", false) else {
            return false;
        };
        self.bulk_out.send((bytes, held)).is_ok()
    }

    /// Takes a guest's bulk streams on the host, avoiding `serde_json::Value`
    /// DOM rebuilds when forwarding payloads to other guests, and raises the
    /// ordered control-stream frame cap for the admitted peer.
    pub(crate) fn accept_bulk_host(&mut self, peer: PeerId, host_id: PeerId, net: &mpsc::UnboundedSender<Net>) {
        self.allow_large_frames();
        let (conn, wire, net) = (self.conn.clone(), self.id, net.clone());
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BULK));
        self.tasks.push(tokio::spawn(async move {
            loop {
                let Ok(permit) = slots.clone().acquire_owned().await else {
                    break;
                };
                let Ok(mut stream) = conn.accept_uni().await else {
                    break;
                };
                let (peer, host_id, net) = (peer.clone(), host_id.clone(), net.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    match tokio::time::timeout(BULK_READ_TIMEOUT, frame::read_raw(&mut stream, BULK_CAP)).await {
                        Ok(Ok(Some(body))) => match frame::split_payload_frame(&body) {
                            Ok(Some((to, range))) => {
                                let raw = &body[range];
                                let for_host = to.is_none() || to.as_ref() == Some(&host_id);
                                let for_guests = to.is_none() || (to.as_ref() != Some(&host_id) && to.as_ref() != Some(&peer));
                                let forwarded = if for_guests {
                                    // Don't deliver locally when the stamped frame exceeds `BULK_CAP`
                                    // and can't be forwarded, so host and guest state never diverge.
                                    let Some(bytes) = frame::encode_raw_payload(Some(&peer), to.as_ref(), raw) else {
                                        return;
                                    };
                                    Some(bytes)
                                } else {
                                    None
                                };
                                let host_value = if for_host {
                                    match serde_json::from_slice::<serde_json::Value>(raw) {
                                        Ok(value) => Some(value),
                                        Err(err) => {
                                            log::debug!("Live Share: invalid bulk payload from {peer}: {err:#}");
                                            return;
                                        }
                                    }
                                } else {
                                    if let Err(err) = serde_json::from_slice::<serde::de::IgnoredAny>(raw) {
                                        log::debug!("Live Share: invalid bulk payload from {peer}: {err:#}");
                                        return;
                                    }
                                    None
                                };
                                let _ = net.send(Net::BulkPayload { peer, wire, to, forwarded, host_value });
                            }
                            Ok(None) => {}
                            Err(err) => log::debug!("Live Share: a bulk payload from {peer} broke off: {err:#}"),
                        },
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => log::debug!("Live Share: a bulk payload from {peer} broke off: {err:#}"),
                        Err(_) => log::debug!("Live Share: a bulk payload from {peer} timed out"),
                    }
                });
            }
        }));
    }

    /// Takes the peer's bulk streams from now on, bounded by a concurrency cap,
    /// and raises the ordered control-stream frame cap for the admitted peer.
    pub(crate) fn accept_bulk(&mut self, peer: PeerId, net: &mpsc::UnboundedSender<Net>) {
        self.allow_large_frames();
        let (conn, wire, net) = (self.conn.clone(), self.id, net.clone());
        let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BULK));
        self.tasks.push(tokio::spawn(async move {
            loop {
                let Ok(permit) = slots.clone().acquire_owned().await else {
                    break;
                };
                let Ok(mut stream) = conn.accept_uni().await else {
                    break;
                };
                let (peer, net) = (peer.clone(), net.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    match tokio::time::timeout(BULK_READ_TIMEOUT, frame::read(&mut stream, BULK_CAP)).await {
                        Ok(Ok(Some(frame))) => {
                            let _ = net.send(Net::Bulk { peer, wire, frame });
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => log::debug!("Live Share: a bulk payload from {peer} broke off: {err:#}"),
                        Err(_) => log::debug!("Live Share: a bulk payload from {peer} timed out"),
                    }
                });
            }
        }));
    }

    /// Sends a last frame and closes the connection once it's through, or
    /// after a moment when the peer isn't reading. Returns the task to await.
    pub(crate) fn close(self, last: Option<&Frame>) -> JoinHandle<()> {
        if let Some(bytes) = last.and_then(frame::encode) {
            let _ = self.priority_out.send(PriorityOut::Frame(bytes, None));
        }
        let _ = self.priority_out.send(PriorityOut::Close);
        for task in &self.tasks {
            task.abort();
        }
        let (conn, mut writer) = (self.conn, self.writer);
        tokio::spawn(async move {
            if tokio::time::timeout(2 * GOODBYE_TIME, &mut writer).await.is_err() {
                writer.abort();
                conn.close(0u32.into(), b"bye");
            }
        })
    }

    /// Bytes waiting on the control stream, and bulk bytes on their way.
    #[cfg(test)]
    pub(crate) fn queued(&self) -> (usize, usize) {
        (self.control.used(), self.bulk.used())
    }

    /// Closes the connection now, as a network failure would.
    #[cfg(test)]
    pub(crate) fn sever(self) {
        self.conn.close(1u32.into(), b"severed");
    }
}

/// Bytes waiting to go out to a peer, against a cap.
struct Budget {
    used: Arc<AtomicUsize>,
    cap: usize,
    /// Whether it turned something away since it last took something.
    full: AtomicBool,
}

/// Bytes held against a [`Budget`] until dropped.
struct Held {
    used: Arc<AtomicUsize>,
    len: usize,
}

impl Budget {
    fn new(cap: usize) -> Budget {
        Budget { used: Arc::new(AtomicUsize::new(0)), cap, full: AtomicBool::new(false) }
    }

    /// Holds `len` bytes, or `None` (with a log line when it starts
    /// turning things away) when they'd go over the cap. When `allow_oversize_when_empty`
    /// is set, a single large frame (up to [`BULK_CAP`]) may pass through an
    /// empty queue so ordered sends bigger than [`CONTROL_QUEUE_CAP`] still go out.
    fn hold(&self, len: usize, peer: &PeerId, what: &str, allow_oversize_when_empty: bool) -> Option<Held> {
        let fits = self.used.try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            (used + len <= self.cap || (allow_oversize_when_empty && used == 0)).then_some(used + len)
        });
        if fits.is_ok() {
            self.full.store(false, Ordering::Relaxed);
            return Some(Held { used: self.used.clone(), len });
        }
        if !self.full.swap(true, Ordering::Relaxed) {
            log::warn!(
                "Live Share: {} isn't taking {what} ({} MiB waiting); dropping them until it catches up",
                peer.short(),
                self.cap >> 20
            );
        }
        None
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.used.fetch_sub(self.len, Ordering::AcqRel);
    }
}

async fn write(
    conn: Connection,
    mut send: SendStream,
    mut priority: mpsc::UnboundedReceiver<PriorityOut>,
    mut payloads: mpsc::UnboundedReceiver<PayloadOut>,
) {
    loop {
        // Always drain queued protocol control frames before user payloads so
        // membership and lifecycle frames jump ahead of payload bursts.
        let next = match priority.try_recv() {
            Ok(item) => Ok(item),
            Err(_) => tokio::select! {
                biased;
                Some(item) = priority.recv() => Ok(item),
                Some(payload) = payloads.recv() => Err(payload),
                else => break,
            },
        };
        match next {
            Ok(PriorityOut::Frame(bytes, held)) => {
                drop(held);
                if send.write_all(&bytes).await.is_err() {
                    return;
                }
            }
            Ok(PriorityOut::Close) => break,
            Err(PayloadOut { bytes, held }) => {
                // The frame leaves the queue: the budget counts what waits.
                drop(held);
                if send.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        }
    }
    let _ = send.finish();
    let _ = tokio::time::timeout(GOODBYE_TIME, send.stopped()).await;
    conn.close(0u32.into(), b"bye");
}

async fn write_bulk(conn: Connection, mut out: mpsc::UnboundedReceiver<(Bytes, Held)>) {
    while let Some((bytes, held)) = out.recv().await {
        let sent = async {
            let mut stream = conn.open_uni().await?;
            stream.write_all(&bytes).await?;
            drop(held);
            stream.finish()?;
            anyhow::Ok(())
        };
        if let Err(err) = sent.await {
            log::debug!("Live Share: a bulk payload didn't go out: {err:#}");
            if conn.close_reason().is_some() {
                return;
            }
        }
    }
}

async fn read(
    peer: PeerId,
    wire: u64,
    conn: Connection,
    mut recv: RecvStream,
    read_cap: Arc<AtomicUsize>,
    net: mpsc::UnboundedSender<Net>,
) {
    let reason = loop {
        match frame::read_with(&mut recv, || read_cap.load(Ordering::Acquire)).await {
            Ok(Some(frame)) => {
                if net.send(Net::Frame { peer: peer.clone(), wire, frame }).is_err() {
                    return;
                }
            }
            Ok(None) => break "the connection closed".to_owned(),
            Err(err) => {
                break match conn.close_reason() {
                    Some(closed) => closed.to_string(),
                    None => format!("{err:#}"),
                };
            }
        }
    };
    let _ = net.send(Net::Gone { peer, wire, reason });
}

/// Ping round trips in flight.
#[derive(Default)]
pub(crate) struct Pings {
    next: u64,
    sent: HashMap<u64, (PeerId, Instant)>,
}

impl Pings {
    pub(crate) fn ping(&mut self, peer: &PeerId) -> Frame {
        self.next += 1;
        self.sent.insert(self.next, (peer.clone(), Instant::now()));
        Frame::Ping { nonce: self.next }
    }

    /// The [`ShareEvent::Link`] a pong from `peer` completes.
    pub(crate) fn pong(&mut self, peer: &PeerId, nonce: u64, conn: &Connection) -> Option<ShareEvent> {
        let (pinged, at) = self.sent.remove(&nonce)?;
        (&pinged == peer).then(|| ShareEvent::Link { peer: pinged, rtt_ms: at.elapsed().as_millis() as u64, direct: is_direct(conn) })
    }

    /// Forgets pings that never got an answer.
    pub(crate) fn prune(&mut self) {
        self.sent.retain(|_, (_, at)| at.elapsed() < RECONNECT_WINDOW);
    }
}

/// Small frames waiting for a peer's connection to come back; the oldest go
/// when they'd take more than [`BACKLOG_CAP`] bytes.
#[derive(Default)]
pub(crate) struct Backlog {
    frames: VecDeque<Bytes>,
    bytes: usize,
}

impl Backlog {
    pub(crate) fn push(&mut self, bytes: Bytes) {
        self.bytes += bytes.len();
        self.frames.push_back(bytes);
        let mut dropped = 0;
        while self.bytes > BACKLOG_CAP
            && let Some(oldest) = self.frames.pop_front()
        {
            self.bytes -= oldest.len();
            dropped += 1;
        }
        if dropped > 0 {
            log::debug!("Live Share: dropped {dropped} old messages for a peer that's away");
        }
    }

    pub(crate) fn flush(&mut self, wire: &Wire) {
        self.bytes = 0;
        for bytes in self.frames.drain(..) {
            wire.send(bytes);
        }
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}
