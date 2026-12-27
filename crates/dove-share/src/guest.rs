//! A guest's side: getting in, staying connected, and talking through the host.

use std::time::{Duration, Instant};

use iroh::{Endpoint, EndpointAddr};
use tokio::sync::mpsc;

use crate::frame::{self, Frame};
use crate::net::{Backlog, Net, PING_EVERY, Pings, RECONNECT_WINDOW, Wire};
use crate::{ALPN, Api, PROTOCOL, PeerId, PeerInfo, Peers, ShareEvent};

/// How long one connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// The pause between connection attempts.
const RETRY_PAUSE: Duration = Duration::from_secs(1);
/// How long an initial join waits for the host to approve (matches the host's
/// 5-minute admission window plus a small margin for its denial to arrive).
const JOIN_WELCOME_TIMEOUT: Duration = Duration::from_secs(5 * 60 + 10);
/// How long a reconnect waits for the host's immediate welcome.
const RECONNECT_WELCOME_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
pub(crate) struct GuestTimeouts {
    pub(crate) connect: Duration,
    pub(crate) retry_pause: Duration,
    pub(crate) reconnect_window: Duration,
    pub(crate) join_welcome: Duration,
    pub(crate) reconnect_welcome: Duration,
    pub(crate) tick: Duration,
}

impl Default for GuestTimeouts {
    fn default() -> Self {
        Self {
            connect: CONNECT_TIMEOUT,
            retry_pause: RETRY_PAUSE,
            reconnect_window: RECONNECT_WINDOW,
            join_welcome: JOIN_WELCOME_TIMEOUT,
            reconnect_welcome: RECONNECT_WELCOME_TIMEOUT,
            tick: Duration::from_secs(1),
        }
    }
}

pub(crate) struct Guest {
    me: PeerInfo,
    endpoint: Endpoint,
    addr: EndpointAddr,
    host_id: PeerId,
    events: smol::channel::Sender<ShareEvent>,
    peers: Peers,
    net: mpsc::UnboundedSender<Net>,
    net_rx: mpsc::UnboundedReceiver<Net>,
    timeouts: GuestTimeouts,
    next_wire: u64,
    wire: Option<Wire>,
    /// Whether the current connection got the host's welcome.
    welcomed: bool,
    /// When the current un-welcomed connection sent `Hello`.
    connected_at: Option<Instant>,
    /// Whether the host ever let us in.
    admitted: bool,
    /// Since when we've been trying to reach or get welcomed back by the host.
    /// Cleared on initial connect (where `join_welcome` bounds the approval
    /// wait) and, once admitted, only cleared when `Welcome` arrives — so
    /// repeated failed reconnect attempts cannot reset the window forever.
    offline: Option<Instant>,
    host: Option<PeerInfo>,
    /// The other guests.
    others: Vec<PeerInfo>,
    backlog: Backlog,
    pings: Pings,
    last_ping: Option<Instant>,
    last_error: String,
}

/// Whether the session goes on after a step.
enum Flow {
    Go,
    Stop(ShareEvent),
}

impl Guest {
    pub(crate) fn new(
        endpoint: Endpoint,
        addr: EndpointAddr,
        me: PeerInfo,
        events: smol::channel::Sender<ShareEvent>,
        peers: Peers,
        timeouts: GuestTimeouts,
    ) -> Guest {
        let (net, net_rx) = mpsc::unbounded_channel();
        Guest {
            me,
            endpoint,
            host_id: PeerId::of(addr.id),
            addr,
            events,
            peers,
            net,
            net_rx,
            timeouts,
            next_wire: 0,
            wire: None,
            welcomed: false,
            connected_at: None,
            admitted: false,
            offline: Some(Instant::now()),
            host: None,
            others: Vec::new(),
            backlog: Backlog::default(),
            pings: Pings::default(),
            last_ping: None,
            last_error: String::new(),
        }
    }

    pub(crate) async fn run(mut self, mut api: mpsc::UnboundedReceiver<Api>) {
        self.connect(Duration::ZERO);
        let mut tick = tokio::time::interval(self.timeouts.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let last = loop {
            let flow = tokio::select! {
                next = api.recv() => match next {
                    Some(Api::End) | None => {
                        break ShareEvent::Ended("You left the session.".into());
                    }
                    Some(next) => self.api(next),
                },
                Some(next) = self.net_rx.recv() => self.net(next),
                _ = tick.tick() => self.tick(),
            };
            if let Flow::Stop(last) = flow {
                break last;
            }
        };
        if let Some(wire) = self.wire.take() {
            let _ = wire.close(Some(&Frame::Bye { reason: "Left the session.".into() })).await;
        }
        self.peers.set(Vec::new());
        self.endpoint.close().await;
        let _ = self.events.try_send(last);
    }

    fn api(&mut self, api: Api) -> Flow {
        match api {
            Api::Send { to, payload, bulk } => {
                let Some(bytes) = frame::encode_payload(None, to.as_ref(), &payload) else {
                    return Flow::Go;
                };
                self.send_encoded(bytes, bulk);
            }
            Api::SendRaw { to, payload_json, bulk } => {
                let Some(bytes) = frame::encode_raw_payload(None, to.as_ref(), &payload_json) else {
                    return Flow::Go;
                };
                self.send_encoded(bytes, bulk);
            }
            Api::Admit(..) | Api::Remove(_) | Api::End => {}
            #[cfg(test)]
            Api::Drop => {
                if let Some(wire) = self.wire.take() {
                    wire.sever();
                    return self.lost("severed for a test".into());
                }
            }
        }
        Flow::Go
    }

    fn net(&mut self, net: Net) -> Flow {
        match net {
            Net::Connected { conn, send, recv } => {
                if self.offline_expired() {
                    conn.close(0u32.into(), b"timeout");
                    return self.stop_offline();
                }
                self.next_wire += 1;
                let wire = Wire::new(self.next_wire, self.host_id.clone(), conn, send, recv, &self.net);
                wire.allow_large_frames();
                wire.send_control_frame(&Frame::Hello { protocol: PROTOCOL, info: self.me.clone() });
                self.wire = Some(wire);
                self.connected_at = Some(Instant::now());
                if !self.admitted {
                    // Initial join is now waiting for host approval, bounded by
                    // `join_welcome` rather than `reconnect_window`.
                    self.offline = None;
                }
                Flow::Go
            }
            Net::ConnectFailed(reason) => {
                self.last_error = reason;
                if self.offline_expired() {
                    return self.stop_offline();
                }
                self.connect(self.timeouts.retry_pause);
                Flow::Go
            }
            Net::Frame { wire, frame, .. } => {
                if self.wire.as_ref().is_some_and(|current| current.id == wire) {
                    self.frame(frame)
                } else {
                    Flow::Go
                }
            }
            Net::Bulk { peer: _, wire, frame } => {
                if self.wire.as_ref().is_some_and(|current| current.id == wire)
                    && let Frame::Payload { from, payload, .. } = frame
                {
                    let from = from.unwrap_or_else(|| self.host_id.clone());
                    self.emit(ShareEvent::Payload { from, payload });
                }
                Flow::Go
            }
            Net::Gone { wire, reason, .. } => {
                if self.wire.as_ref().is_some_and(|current| current.id == wire) {
                    self.wire = None;
                    return self.lost(reason);
                }
                Flow::Go
            }
            Net::Hello { .. } | Net::BulkPayload { .. } => Flow::Go,
        }
    }

    fn send_encoded(&mut self, bytes: frame::Bytes, bulk: bool) {
        match (&self.wire, self.welcomed, bulk) {
            (Some(wire), true, true) => {
                wire.send_bulk(bytes);
            }
            (Some(wire), true, false) => {
                wire.send(bytes);
            }
            (_, _, true) => log::debug!("Live Share: dropped a bulk payload (not connected)"),
            (_, _, false) => self.backlog.push(bytes),
        }
    }

    /// The connection dropped: try to get back in, unless we never got in.
    fn lost(&mut self, reason: String) -> Flow {
        self.welcomed = false;
        self.connected_at = None;
        if !self.admitted {
            return Flow::Stop(ShareEvent::Ended(format!("Lost the connection to the host before it answered: {reason}")));
        }
        self.last_error = reason.clone();
        let first_drop = self.offline.is_none();
        if first_drop {
            self.offline = Some(Instant::now());
        }
        if self.offline_expired() {
            return self.stop_offline();
        }
        log::info!("Live Share: lost the connection to the host ({reason}); reconnecting");
        self.connect(if first_drop { Duration::ZERO } else { self.timeouts.retry_pause });
        Flow::Go
    }

    fn offline_expired(&self) -> bool {
        self.offline.is_some_and(|at| at.elapsed() >= self.timeouts.reconnect_window)
    }

    fn stop_offline(&self) -> Flow {
        let what = if self.admitted { "Lost the connection to the host" } else { "Couldn't reach the host" };
        let msg = if self.last_error.is_empty() { what.to_owned() } else { format!("{what}: {}", self.last_error) };
        Flow::Stop(ShareEvent::Ended(msg))
    }

    fn frame(&mut self, frame: Frame) -> Flow {
        match frame {
            Frame::Welcome { host, peers } => self.welcome(host, peers),
            Frame::Denied { reason } => {
                return Flow::Stop(if self.admitted {
                    ShareEvent::Ended(format!("The host didn't let you back in: {reason}"))
                } else {
                    ShareEvent::Denied(reason)
                });
            }
            Frame::Bye { reason } => return Flow::Stop(ShareEvent::Ended(reason)),
            Frame::Payload { from, payload, .. } => {
                let from = from.unwrap_or_else(|| self.host_id.clone());
                self.emit(ShareEvent::Payload { from, payload });
            }
            Frame::PeerJoined { info } => {
                match self.others.iter_mut().find(|other| other.id == info.id) {
                    Some(other) => *other = info.clone(),
                    None => self.others.push(info.clone()),
                }
                self.sync_peers();
                self.emit(ShareEvent::PeerJoined(info));
            }
            Frame::PeerLeft { peer, reason } => {
                self.others.retain(|other| other.id != peer);
                self.sync_peers();
                self.emit(ShareEvent::PeerLeft { peer, reason });
            }
            Frame::Ping { nonce } => {
                if let Some(wire) = &self.wire {
                    wire.send_control_frame(&Frame::Pong { nonce });
                }
            }
            Frame::Pong { nonce } => {
                let link = self.wire.as_ref().and_then(|wire| self.pings.pong(&self.host_id, nonce, &wire.conn));
                if let Some(link) = link {
                    self.emit(link);
                }
            }
            Frame::Hello { .. } => {}
        }
        Flow::Go
    }

    fn welcome(&mut self, host: PeerInfo, peers: Vec<PeerInfo>) {
        let Some(wire) = &mut self.wire else { return };
        self.welcomed = true;
        self.connected_at = None;
        self.offline = None;
        wire.accept_bulk(self.host_id.clone(), &self.net);
        self.backlog.flush(wire);
        if self.admitted {
            // Back after a drop: say who left meanwhile; Admitted has the rest.
            let gone: Vec<PeerId> =
                self.others.iter().filter(|other| !peers.iter().any(|peer| peer.id == other.id)).map(|other| other.id.clone()).collect();
            for peer in gone {
                self.emit(ShareEvent::PeerLeft { peer, reason: "Left while you were disconnected.".into() });
            }
        }
        self.admitted = true;
        self.host = Some(host.clone());
        self.others = peers.clone();
        self.sync_peers();
        self.emit(ShareEvent::Admitted { host, peers });
    }

    fn tick(&mut self) -> Flow {
        if !self.welcomed && self.offline_expired() {
            if let Some(wire) = self.wire.take() {
                drop(wire.close(None));
            }
            self.connected_at = None;
            return self.stop_offline();
        }
        if !self.welcomed
            && self.wire.is_some()
            && let Some(connected_at) = self.connected_at
        {
            let limit = if self.admitted { self.timeouts.reconnect_welcome } else { self.timeouts.join_welcome };
            if connected_at.elapsed() >= limit {
                if let Some(wire) = self.wire.take() {
                    drop(wire.close(None));
                }
                self.connected_at = None;
                if !self.admitted {
                    return Flow::Stop(ShareEvent::Ended("The host didn't answer in time.".into()));
                }
                return self.lost("the host didn't answer in time".into());
            }
        }
        if self.welcomed && self.last_ping.is_none_or(|at| at.elapsed() >= PING_EVERY) {
            self.last_ping = Some(Instant::now());
            self.pings.prune();
            if let Some(wire) = &self.wire {
                wire.send_control_frame(&self.pings.ping(&self.host_id));
            }
        }
        Flow::Go
    }

    /// Tries to connect to the host after `delay`; the outcome comes back as
    /// [`Net::Connected`] or [`Net::ConnectFailed`].
    fn connect(&self, delay: Duration) {
        let (endpoint, addr, net, timeout) = (self.endpoint.clone(), self.addr.clone(), self.net.clone(), self.timeouts.connect);
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let attempt = async {
                let conn = endpoint.connect(addr, ALPN).await?;
                let (send, recv) = conn.open_bi().await?;
                anyhow::Ok(Net::Connected { conn, send, recv })
            };
            let outcome = match tokio::time::timeout(timeout, attempt).await {
                Ok(Ok(connected)) => connected,
                Ok(Err(err)) => Net::ConnectFailed(format!("{err:#}")),
                Err(_) => Net::ConnectFailed("timed out".into()),
            };
            let _ = net.send(outcome);
        });
    }

    fn sync_peers(&self) {
        self.peers.set(self.host.iter().chain(&self.others).cloned().collect());
    }

    fn emit(&self, event: ShareEvent) {
        let _ = self.events.try_send(event);
    }
}
