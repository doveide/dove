//! The host's side: admitting guests and routing everyone's frames.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::Endpoint;
use iroh::endpoint::{Incoming, SendStream};
use serde_json::Value;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::frame::{self, Bytes, CONTROL_CAP, Frame};
use crate::net::{Backlog, Net, PING_EVERY, Pings, RECONNECT_WINDOW, Wire};
use crate::{Api, PeerId, PeerInfo, Peers, ShareEvent};

/// Maximum un-admitted peers held waiting for host approval at once.
const MAX_PENDING_PEERS: usize = 16;
/// Maximum incoming connections completing their handshake at once.
const MAX_CONCURRENT_HANDSHAKES: usize = MAX_PENDING_PEERS * 2;
/// How long a join request waits for the host's answer.
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How long a new connection gets to say hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Host {
    me: PeerInfo,
    endpoint: Endpoint,
    events: smol::channel::Sender<ShareEvent>,
    peers: Peers,
    net: mpsc::UnboundedSender<Net>,
    net_rx: mpsc::UnboundedReceiver<Net>,
    next_wire: u64,
    /// Join requests waiting for an answer.
    pending: HashMap<PeerId, Pending>,
    guests: HashMap<PeerId, Guest>,
    /// Everyone let in during this session who didn't leave or get removed:
    /// they get back in without asking after their connection drops.
    admitted: HashSet<PeerId>,
    pings: Pings,
    last_ping: Option<Instant>,
}

struct Pending {
    info: PeerInfo,
    wire: Wire,
    asked: Instant,
}

struct Guest {
    info: PeerInfo,
    /// `None` while the connection is down.
    wire: Option<Wire>,
    lost: Option<Instant>,
    backlog: Backlog,
}

impl Guest {
    fn send(&mut self, bytes: Bytes) {
        match &self.wire {
            Some(wire) => {
                wire.send(bytes);
            }
            None => self.backlog.push(bytes),
        }
    }

    /// Sends a protocol control frame on the priority lane when connected.
    /// Offline guests receive a fresh `Welcome` roster snapshot on reconnect,
    /// so membership and ping frames aren't queued in the payload backlog.
    fn send_control(&self, bytes: Bytes) {
        if let Some(wire) = &self.wire {
            wire.send_control(bytes);
        }
    }
}

impl Host {
    pub(crate) fn new(endpoint: Endpoint, me: PeerInfo, events: smol::channel::Sender<ShareEvent>, peers: Peers) -> Host {
        let (net, net_rx) = mpsc::unbounded_channel();
        Host {
            me,
            endpoint,
            events,
            peers,
            net,
            net_rx,
            next_wire: 0,
            pending: HashMap::new(),
            guests: HashMap::new(),
            admitted: HashSet::new(),
            pings: Pings::default(),
            last_ping: None,
        }
    }

    pub(crate) async fn run(mut self, mut api: mpsc::UnboundedReceiver<Api>) {
        let acceptor = tokio::spawn(accept_with_limit(self.endpoint.clone(), self.net.clone(), MAX_CONCURRENT_HANDSHAKES));
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                next = api.recv() => match next {
                    Some(Api::End) | None => break,
                    Some(next) => self.api(next),
                },
                Some(next) = self.net_rx.recv() => self.net(next),
                _ = tick.tick() => self.tick(),
            }
        }
        acceptor.abort();
        self.end().await;
    }

    fn api(&mut self, api: Api) {
        match api {
            Api::Admit(peer, true) => self.admit(peer),
            Api::Admit(peer, false) => {
                if let Some(pending) = self.pending.remove(&peer) {
                    drop(pending.wire.close(Some(&Frame::Denied { reason: "The host declined.".into() })));
                }
            }
            Api::Remove(peer) => self.remove(peer),
            Api::Send { to, payload, bulk } => {
                let from = self.me.id.clone();
                match to {
                    Some(to) if to != from => self.forward(&from, Some(&to), &payload, bulk),
                    Some(_) => {}
                    None => self.forward(&from, None, &payload, bulk),
                }
            }
            Api::SendRaw { to, payload_json, bulk } => {
                let from = self.me.id.clone();
                match to {
                    Some(to) if to != from => self.forward_raw(&from, Some(&to), &payload_json, bulk),
                    Some(_) => {}
                    None => self.forward_raw(&from, None, &payload_json, bulk),
                }
            }
            Api::End => {}
            #[cfg(test)]
            Api::Drop => {
                for guest in self.guests.values_mut() {
                    if let Some(wire) = guest.wire.take() {
                        wire.sever();
                    }
                }
            }
        }
    }

    fn net(&mut self, net: Net) {
        match net {
            Net::Hello { conn, send, recv, info } => {
                let id = info.id.clone();
                if !self.guests.contains_key(&id)
                    && !self.admitted.contains(&id)
                    && !self.pending.contains_key(&id)
                    && self.pending.len() >= MAX_PENDING_PEERS
                {
                    drop(recv);
                    tokio::spawn(async move {
                        turn_away(send, "Too many pending join requests.").await;
                        conn.close(0u32.into(), b"denied");
                    });
                    return;
                }
                self.next_wire += 1;
                let mut wire = Wire::new(self.next_wire, id.clone(), conn, send, recv, &self.net);
                if let Some(guest) = self.guests.get_mut(&id) {
                    // Back after a drop (or a connection we hadn't seen fail yet).
                    log::info!("Live Share: {} reconnected", guest.info.name);
                    guest.info = info;
                    wire.accept_bulk_host(id.clone(), self.me.id.clone(), &self.net);
                    if let Some(old) = guest.wire.replace(wire) {
                        drop(old.close(None));
                    }
                    guest.lost = None;
                    self.welcome(&id);
                } else if self.admitted.contains(&id) {
                    self.add_guest(info, wire);
                } else {
                    if let Some(old) = self.pending.remove(&id) {
                        drop(old.wire.close(None));
                    }
                    self.emit(ShareEvent::JoinRequest(info.clone()));
                    self.pending.insert(id, Pending { info, wire, asked: Instant::now() });
                }
            }
            Net::Frame { peer, wire, frame } => self.frame(peer, wire, frame),
            Net::Bulk { peer, wire, frame } => {
                if let Frame::Payload { to, payload, .. } = frame
                    && self.is_current(&peer, wire)
                {
                    self.route(&peer, to.as_ref(), payload, true);
                }
            }
            Net::BulkPayload { peer, wire, to, forwarded, host_value } => {
                if self.is_current(&peer, wire) {
                    if let Some(bytes) = forwarded {
                        self.forward_encoded(&peer, to.as_ref(), bytes, true);
                    }
                    if let Some(payload) = host_value {
                        self.emit(ShareEvent::Payload { from: peer, payload });
                    }
                }
            }
            Net::Gone { peer, wire, reason } => {
                if self.pending.get(&peer).is_some_and(|pending| pending.wire.id == wire) {
                    self.pending.remove(&peer);
                    self.emit(ShareEvent::PeerLeft { peer, reason: "They stopped waiting.".into() });
                } else if let Some(guest) = self.guests.get_mut(&peer)
                    && guest.wire.as_ref().is_some_and(|current| current.id == wire)
                {
                    log::info!("Live Share: lost {}: {reason}", guest.info.name);
                    guest.wire = None;
                    guest.lost = Some(Instant::now());
                }
            }
            Net::Connected { .. } | Net::ConnectFailed(_) => {}
        }
    }

    fn frame(&mut self, peer: PeerId, wire: u64, frame: Frame) {
        if let Frame::Bye { reason } = &frame
            && self.pending.get(&peer).is_some_and(|pending| pending.wire.id == wire)
        {
            self.pending.remove(&peer);
            self.emit(ShareEvent::PeerLeft { peer, reason: reason.clone() });
            return;
        }
        if !self.is_current(&peer, wire) {
            return;
        }
        match frame {
            Frame::Payload { to, payload, .. } => self.route(&peer, to.as_ref(), payload, false),
            Frame::Ping { nonce } => {
                if let Some(guest) = self.guests.get(&peer)
                    && let Some(wire) = &guest.wire
                {
                    wire.send_control_frame(&Frame::Pong { nonce });
                }
            }
            Frame::Pong { nonce } => {
                let link = self.guests[&peer].wire.as_ref().and_then(|wire| self.pings.pong(&peer, nonce, &wire.conn));
                if let Some(link) = link {
                    self.emit(link);
                }
            }
            Frame::Bye { reason } => {
                self.admitted.remove(&peer);
                self.drop_guest(peer, reason);
            }
            Frame::Hello { .. } | Frame::Welcome { .. } | Frame::Denied { .. } | Frame::PeerJoined { .. } | Frame::PeerLeft { .. } => {}
        }
    }

    fn is_current(&self, peer: &PeerId, wire: u64) -> bool {
        self.guests.get(peer).and_then(|guest| guest.wire.as_ref()).is_some_and(|current| current.id == wire)
    }

    fn tick(&mut self) {
        let expired: Vec<PeerId> =
            self.pending.iter().filter(|(_, pending)| pending.asked.elapsed() >= ADMISSION_TIMEOUT).map(|(id, _)| id.clone()).collect();
        for peer in expired {
            if let Some(pending) = self.pending.remove(&peer) {
                drop(pending.wire.close(Some(&Frame::Denied { reason: "The host didn't answer in time.".into() })));
                self.emit(ShareEvent::PeerLeft { peer, reason: "The request timed out.".into() });
            }
        }
        // A little longer than the guest tries, so a last attempt can land.
        let lost: Vec<PeerId> = self
            .guests
            .iter()
            .filter(|(_, guest)| guest.lost.is_some_and(|at| at.elapsed() >= RECONNECT_WINDOW + PING_EVERY))
            .map(|(id, _)| id.clone())
            .collect();
        for peer in lost {
            self.drop_guest(peer, "Lost the connection.".into());
        }
        if self.last_ping.is_none_or(|at| at.elapsed() >= PING_EVERY) {
            self.last_ping = Some(Instant::now());
            self.pings.prune();
            for (id, guest) in &self.guests {
                if let Some(wire) = &guest.wire {
                    wire.send_control_frame(&self.pings.ping(id));
                }
            }
        }
    }

    fn admit(&mut self, peer: PeerId) {
        let Some(Pending { info, wire, .. }) = self.pending.remove(&peer) else {
            return;
        };
        self.admitted.insert(peer);
        self.add_guest(info, wire);
    }

    fn add_guest(&mut self, info: PeerInfo, mut wire: Wire) {
        let id = info.id.clone();
        wire.accept_bulk_host(id.clone(), self.me.id.clone(), &self.net);
        self.guests.insert(id.clone(), Guest { info, wire: Some(wire), lost: None, backlog: Backlog::default() });
        self.welcome(&id);
    }

    /// Lets a guest in (again): tells it who's here, sends what waited for
    /// it, and tells everyone else it joined.
    fn welcome(&mut self, id: &PeerId) {
        let peers: Vec<PeerInfo> = self.guests.values().filter(|guest| &guest.info.id != id).map(|guest| guest.info.clone()).collect();
        let guest = self.guests.get_mut(id).expect("welcomed guest");
        let Some(wire) = &guest.wire else { return };
        wire.send_control_frame(&Frame::Welcome { host: self.me.clone(), peers });
        guest.backlog.flush(wire);
        wire.send_control_frame(&self.pings.ping(id));
        let info = guest.info.clone();
        if let Some(bytes) = frame::encode(&Frame::PeerJoined { info: info.clone() }) {
            for other in self.guests.values().filter(|other| &other.info.id != id) {
                other.send_control(bytes.clone());
            }
        }
        self.sync_peers();
        self.emit(ShareEvent::PeerJoined(info));
    }

    fn remove(&mut self, peer: PeerId) {
        self.admitted.remove(&peer);
        if let Some(pending) = self.pending.remove(&peer) {
            drop(pending.wire.close(Some(&Frame::Denied { reason: "The host declined.".into() })));
            return;
        }
        if let Some(guest) = self.guests.get_mut(&peer)
            && let Some(wire) = guest.wire.take()
        {
            drop(wire.close(Some(&Frame::Bye { reason: "The host removed you from the session.".into() })));
        }
        self.drop_guest(peer, "Removed by the host.".into());
    }

    /// Takes a guest out of the session and tells everyone.
    fn drop_guest(&mut self, peer: PeerId, reason: String) {
        self.admitted.remove(&peer);
        let Some(guest) = self.guests.remove(&peer) else { return };
        if let Some(wire) = guest.wire {
            drop(wire.close(None));
        }
        if let Some(bytes) = frame::encode(&Frame::PeerLeft { peer: peer.clone(), reason: reason.clone() }) {
            for other in self.guests.values() {
                other.send_control(bytes.clone());
            }
        }
        self.sync_peers();
        self.emit(ShareEvent::PeerLeft { peer, reason });
    }

    /// Delivers what a guest sent: to the host, to another guest, or to
    /// everyone but the sender.
    fn route(&mut self, from: &PeerId, to: Option<&PeerId>, payload: Value, bulk: bool) {
        match to {
            Some(to) if to == &self.me.id => {
                self.emit(ShareEvent::Payload { from: from.clone(), payload });
            }
            Some(to) => {
                if to != from {
                    self.forward(from, Some(to), &payload, bulk);
                }
            }
            None => {
                // Encode the stamped forwarding frame first; if an older or
                // non-standard guest sent a frame that exceeds `BULK_CAP` once
                // stamped, drop it for the host too so host and guests never diverge.
                let Some(bytes) = frame::encode_payload(Some(from), None, &payload) else {
                    return;
                };
                self.forward_encoded(from, None, bytes, bulk);
                self.emit(ShareEvent::Payload { from: from.clone(), payload });
            }
        }
    }

    /// Sends a payload from `from` on to guests: `to`, or all but `from`.
    fn forward(&mut self, from: &PeerId, to: Option<&PeerId>, payload: &Value, bulk: bool) {
        let Some(bytes) = frame::encode_payload(Some(from), to, payload) else { return };
        self.forward_encoded(from, to, bytes, bulk);
    }

    /// Sends pre-serialized JSON payload bytes from `from` on to guests without
    /// building a `serde_json::Value` DOM.
    fn forward_raw(&mut self, from: &PeerId, to: Option<&PeerId>, raw_payload: &[u8], bulk: bool) {
        let Some(bytes) = frame::encode_raw_payload(Some(from), to, raw_payload) else { return };
        self.forward_encoded(from, to, bytes, bulk);
    }

    fn forward_encoded(&mut self, from: &PeerId, to: Option<&PeerId>, bytes: Bytes, bulk: bool) {
        let recipients = self.guests.values_mut().filter(|guest| match to {
            Some(to) => &guest.info.id == to,
            None => &guest.info.id != from,
        });
        for guest in recipients {
            match (&guest.wire, bulk) {
                (Some(wire), true) => {
                    wire.send_bulk(bytes.clone());
                }
                (None, true) => log::debug!("Live Share: dropped a bulk payload for {} (offline)", guest.info.name),
                (_, false) => guest.send(bytes.clone()),
            }
        }
    }

    fn sync_peers(&self) {
        self.peers.set(self.guests.values().map(|guest| guest.info.clone()).collect());
    }

    fn emit(&self, event: ShareEvent) {
        let _ = self.events.try_send(event);
    }

    async fn end(mut self) {
        let reason = format!("{} ended the session.", self.me.name);
        let bye = Frame::Bye { reason };
        let mut writers: Vec<JoinHandle<()>> = Vec::new();
        for (_, pending) in self.pending.drain() {
            writers.push(pending.wire.close(Some(&bye)));
        }
        for (_, guest) in self.guests.drain() {
            if let Some(wire) = guest.wire {
                writers.push(wire.close(Some(&bye)));
            }
        }
        for writer in writers {
            let _ = writer.await;
        }
        self.peers.set(Vec::new());
        self.endpoint.close().await;
        self.emit(ShareEvent::Ended("You ended the session.".into()));
    }
}

pub(crate) async fn accept_with_limit(endpoint: Endpoint, net: mpsc::UnboundedSender<Net>, max_handshakes: usize) {
    accept_with_slots(endpoint, net, Arc::new(Semaphore::new(max_handshakes))).await;
}

pub(crate) async fn accept_with_slots(endpoint: Endpoint, net: mpsc::UnboundedSender<Net>, slots: Arc<Semaphore>) {
    while let Some(incoming) = endpoint.accept().await {
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            log::debug!("Live Share: refused an incoming connection (too many handshakes in flight)");
            incoming.refuse();
            continue;
        };
        let net = net.clone();
        tokio::spawn(async move {
            let _permit = permit;
            handshake(incoming, net).await;
        });
    }
}

/// Takes a new connection up to its hello; turns it away when it can't join.
async fn handshake(incoming: Incoming, net: mpsc::UnboundedSender<Net>) {
    let conn = match incoming.await {
        Ok(conn) => conn,
        Err(err) => {
            log::debug!("Live Share: an incoming connection failed: {err:#}");
            return;
        }
    };
    let id = PeerId::of(conn.remote_id());
    let hello = async {
        let (send, mut recv) = conn.accept_bi().await?;
        let body = frame::read_raw(&mut recv, CONTROL_CAP).await?;
        anyhow::Ok((send, recv, body))
    };
    let (send, recv, body) = match tokio::time::timeout(HELLO_TIMEOUT, hello).await {
        Ok(Ok((send, recv, Some(body)))) => (send, recv, body),
        _ => {
            conn.close(0u32.into(), b"no hello");
            return;
        }
    };
    match frame::hello(&body) {
        Ok(info) => {
            let info = PeerInfo { id, ..info };
            let _ = net.send(Net::Hello { conn, send, recv, info });
        }
        Err(reason) => {
            turn_away(send, &reason).await;
            conn.close(0u32.into(), b"denied");
        }
    }
}

async fn turn_away(mut send: SendStream, reason: &str) {
    if let Some(bytes) = frame::encode(&Frame::Denied { reason: reason.to_owned() }) {
        let _ = send.write_all(&bytes).await;
    }
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), send.stopped()).await;
}
