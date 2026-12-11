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
/// Bytes of small frames kept for a peer while its connection is down.
const BACKLOG_CAP: usize = 8 << 20;
/// Bytes of control frames waiting to go out on a connection.
pub(crate) const CONTROL_QUEUE_CAP: usize = 16 << 20;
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
pub(crate) struct Wire {
    pub(crate) id: u64,
    pub(crate) conn: Connection,
    peer: PeerId,
    out: mpsc::UnboundedSender<Out>,
    control: Budget,
    bulk: Budget,
    writer: JoinHandle<()>,
    tasks: Vec<JoinHandle<()>>,
}

enum Out {
    /// A frame, and its hold on the control budget (none for a goodbye).
    Frame(Bytes, Option<Held>),
    Close,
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
        let (out, out_rx) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write(conn.clone(), send, out_rx));
        let reader = tokio::spawn(read(peer.clone(), id, conn.clone(), recv, net.clone()));
        Wire {
            id,
            conn,
            peer,
            out,
            control: Budget::new(CONTROL_QUEUE_CAP),
            bulk: Budget::new(BULK_QUEUE_CAP),
            writer,
            tasks: vec![reader],
        }
    }

    /// The same wire, holding at most `control` and `bulk` bytes for the
    /// peer instead of [`CONTROL_QUEUE_CAP`] and [`BULK_QUEUE_CAP`].
    #[cfg(test)]
    pub(crate) fn capped(mut self, control: usize, bulk: usize) -> Wire {
        self.control = Budget::new(control);
        self.bulk = Budget::new(bulk);
        self
    }

    /// Queues a frame on the control stream; `false` when it was dropped
    /// because too much is already waiting for the peer.
    pub(crate) fn send(&self, bytes: Bytes) -> bool {
        let Some(held) = self.control.hold(bytes.len(), &self.peer, "messages") else {
            return false;
        };
        self.out.send(Out::Frame(bytes, Some(held))).is_ok()
    }

    pub(crate) fn send_frame(&self, frame: &Frame) {
        if let Some(bytes) = frame::encode(frame) {
            self.send(bytes);
        }
    }

    /// Sends a frame on a stream of its own; `false` when it was dropped
    /// because too much is already on its way to the peer.
    pub(crate) fn send_bulk(&self, bytes: Bytes) -> bool {
        let Some(held) = self.bulk.hold(bytes.len(), &self.peer, "large payloads") else {
            return false;
        };
        let conn = self.conn.clone();
        tokio::spawn(async move {
            let sent = async move {
                let mut stream = conn.open_uni().await?;
                stream.write_all(&bytes).await?;
                drop(held);
                stream.finish()?;
                anyhow::Ok(())
            };
            if let Err(err) = sent.await {
                log::debug!("Live Share: a bulk payload didn't go out: {err:#}");
            }
        });
        true
    }

    /// Takes the peer's bulk streams from now on, bounded by a concurrency cap.
    pub(crate) fn accept_bulk(&mut self, peer: PeerId, net: &mpsc::UnboundedSender<Net>) {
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
            let _ = self.out.send(Out::Frame(bytes, None));
        }
        let _ = self.out.send(Out::Close);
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
    /// turning things away) when they'd go over the cap.
    fn hold(&self, len: usize, peer: &PeerId, what: &str) -> Option<Held> {
        let fits = self.used.try_update(Ordering::AcqRel, Ordering::Acquire, |used| (used + len <= self.cap).then_some(used + len));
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

async fn write(conn: Connection, mut send: SendStream, mut out: mpsc::UnboundedReceiver<Out>) {
    while let Some(next) = out.recv().await {
        match next {
            Out::Frame(bytes, held) => {
                // The frame leaves the queue: the budget counts what waits.
                drop(held);
                if send.write_all(&bytes).await.is_err() {
                    return;
                }
            }
            Out::Close => break,
        }
    }
    let _ = send.finish();
    let _ = tokio::time::timeout(GOODBYE_TIME, send.stopped()).await;
    conn.close(0u32.into(), b"bye");
}

async fn read(peer: PeerId, wire: u64, conn: Connection, mut recv: RecvStream, net: mpsc::UnboundedSender<Net>) {
    let reason = loop {
        match frame::read(&mut recv, CONTROL_CAP).await {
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
