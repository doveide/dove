use std::sync::{Arc, Barrier};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::frame::{self, BULK_CAP, Bytes, CONTROL_CAP, Frame};
use crate::net::{self, Backlog, Wire};
use crate::{ALPN, Identity, Network, PROTOCOL, PeerId, PeerInfo, Session, ShareEvent, parse_link, write_key};

fn info(name: &str) -> PeerInfo {
    PeerInfo { id: PeerId::from(""), name: name.into(), version: "test".into() }
}

/// The session's next event other than a ping's [`ShareEvent::Link`].
fn next(session: &Session) -> ShareEvent {
    let events = session.events();
    smol::block_on(smol::future::or(
        async {
            loop {
                match events.recv().await {
                    Ok(ShareEvent::Link { .. }) => {}
                    Ok(event) => return event,
                    Err(_) => panic!("{}: the session ended without a word", session.me().name),
                }
            }
        },
        async {
            smol::Timer::after(Duration::from_secs(20)).await;
            panic!("{}: no event in 20 s", session.me().name)
        },
    ))
}

fn payload(session: &Session) -> (PeerId, Value) {
    match next(session) {
        ShareEvent::Payload { from, payload } => (from, payload),
        other => panic!("{}: expected a payload, got {other:?}", session.me().name),
    }
}

fn host() -> Session {
    Session::host(&Identity::generate(), info("Hana"), Network::Local).expect("host")
}

/// Joins `host` as `name` and lets them in; `others` see them join.
fn join(host: &Session, name: &str, others: &[&Session]) -> Session {
    let guest = Session::join(&Identity::generate(), &host.link().expect("link"), info(name), Network::Local).expect("join");
    match next(host) {
        ShareEvent::JoinRequest(who) => {
            assert_eq!(who.id, guest.me().id);
            assert_eq!(who.name, name);
            host.admit(&who.id, true);
        }
        other => panic!("expected a join request, got {other:?}"),
    }
    match next(&guest) {
        ShareEvent::Admitted { host: who, peers } => {
            assert_eq!(who.id, host.me().id);
            assert_eq!(peers.len(), others.len());
        }
        other => panic!("expected to be admitted, got {other:?}"),
    }
    for session in std::iter::once(host).chain(others.iter().copied()) {
        assert_eq!(next(session), ShareEvent::PeerJoined(guest.me().clone()));
    }
    guest
}

#[test]
fn host_and_two_guests_talk() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    let (host_id, ann_id, bo_id) = (host.me().id.clone(), ann.me().id.clone(), bo.me().id.clone());

    let mut host_peers: Vec<_> = host.peers().into_iter().map(|peer| peer.id).collect();
    host_peers.sort();
    let mut expected = vec![ann_id.clone(), bo_id.clone()];
    expected.sort();
    assert_eq!(host_peers, expected);
    assert_eq!(ann.peers().into_iter().map(|peer| peer.id).collect::<Vec<_>>(), [host_id.clone(), bo_id.clone()]);

    // Host to a guest, and back.
    host.send(Some(&ann_id), json!({"n": 1}));
    assert_eq!(payload(&ann), (host_id.clone(), json!({"n": 1})));
    ann.send(Some(&host_id), json!({"n": 2}));
    assert_eq!(payload(&host), (ann_id.clone(), json!({"n": 2})));

    // Guest to guest, through the host, in order.
    ann.send(Some(&bo_id), json!({"n": 3}));
    ann.send(Some(&bo_id), json!({"n": 4}));
    assert_eq!(payload(&bo), (ann_id.clone(), json!({"n": 3})));
    assert_eq!(payload(&bo), (ann_id.clone(), json!({"n": 4})));

    // Broadcasts reach everyone else, the host included.
    bo.send(None, json!({"n": 5}));
    assert_eq!(payload(&host), (bo_id.clone(), json!({"n": 5})));
    assert_eq!(payload(&ann), (bo_id.clone(), json!({"n": 5})));
    host.send(None, json!({"n": 6}));
    assert_eq!(payload(&ann), (host_id.clone(), json!({"n": 6})));
    assert_eq!(payload(&bo), (host_id.clone(), json!({"n": 6})));

    // Bulk: bigger than a control frame, host to guest and guest to guest.
    let big = json!({"text": "x".repeat(3 << 20)});
    host.send_bulk(Some(&bo_id), big.clone());
    assert_eq!(payload(&bo), (host_id.clone(), big.clone()));
    ann.send_bulk(Some(&bo_id), big.clone());
    assert_eq!(payload(&bo), (ann_id.clone(), big.clone()));
    // A plain send that's too big goes as bulk.
    ann.send(None, big.clone());
    assert_eq!(payload(&host), (ann_id.clone(), big.clone()));
    assert_eq!(payload(&bo), (ann_id.clone(), big));

    // Nobody got anything they shouldn't have.
    host.send(None, json!("mark"));
    assert_eq!(payload(&ann), (host_id.clone(), json!("mark")));
    assert_eq!(payload(&bo), (host_id.clone(), json!("mark")));

    // Bo leaves.
    bo.end();
    assert!(matches!(next(&bo), ShareEvent::Ended(_)));
    assert!(matches!(next(&host), ShareEvent::PeerLeft { peer, .. } if peer == bo_id));
    assert!(matches!(next(&ann), ShareEvent::PeerLeft { peer, .. } if peer == bo_id));
    assert_eq!(ann.peers().len(), 1);

    // The host ends it.
    host.end();
    match next(&ann) {
        ShareEvent::Ended(reason) => assert!(reason.contains("Hana ended the session"), "{reason}"),
        other => panic!("expected the end, got {other:?}"),
    }
    assert!(matches!(next(&host), ShareEvent::Ended(_)));
    assert!(smol::block_on(ann.events().recv()).is_err());
}

#[test]
fn host_declines_and_removes() {
    let host = host();
    let link = host.link().expect("link");
    let eve = Session::join(&Identity::generate(), &link, info("Eve"), Network::Local).expect("join");
    match next(&host) {
        ShareEvent::JoinRequest(who) => host.admit(&who.id, false),
        other => panic!("expected a join request, got {other:?}"),
    }
    assert!(matches!(next(&eve), ShareEvent::Denied(_)));

    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    host.remove(&ann.me().id);
    assert!(matches!(next(&ann), ShareEvent::Ended(reason) if reason.contains("removed")));
    assert!(matches!(next(&host), ShareEvent::PeerLeft { peer, .. } if peer == ann.me().id));
    assert!(matches!(next(&bo), ShareEvent::PeerLeft { peer, .. } if peer == ann.me().id));
    host.end();
    assert!(matches!(next(&bo), ShareEvent::Ended(_)));
}

#[test]
fn guest_reconnects_without_asking() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    let (host_id, ann_id) = (host.me().id.clone(), ann.me().id.clone());

    ann.drop_connection();
    // Ann is let back in without a prompt; everyone hears she's back.
    match next(&ann) {
        ShareEvent::Admitted { host: who, peers } => {
            assert_eq!(who.id, host_id);
            assert_eq!(peers.len(), 1);
        }
        other => panic!("expected to be let back in, got {other:?}"),
    }
    assert!(matches!(next(&host), ShareEvent::PeerJoined(who) if who.id == ann_id));
    assert!(matches!(next(&bo), ShareEvent::PeerJoined(who) if who.id == ann_id));
    bo.send(Some(&ann_id), json!("welcome back"));
    assert_eq!(payload(&ann), (bo.me().id.clone(), json!("welcome back")));
    host.end();
}

#[test]
fn links_and_ids() {
    let host = host();
    let link = host.link().expect("link");
    let ticket = link.strip_prefix("dove://join/").expect("dove link");
    assert_eq!(parse_link(&link).as_deref(), Some(ticket));
    assert_eq!(parse_link(&format!("Join me: <{link}>.")).as_deref(), Some(ticket));
    assert_eq!(parse_link(&format!("https://example.com/live/{}", ticket.to_uppercase())).as_deref(), Some(ticket));
    assert_eq!(parse_link(ticket).as_deref(), Some(ticket));
    assert_eq!(parse_link("dove://join/nope"), None);
    assert!(Session::join(&Identity::generate(), "nope", info("Ann"), Network::Local).is_err());
    host.end();

    let id = host.me().id.clone();
    let short = id.short();
    assert_eq!(short.len(), 9);
    assert_eq!(short.replace('-', ""), id.as_str()[..8]);

    let dir = std::env::temp_dir().join(format!("dove-share-test-{}", std::process::id()));
    let path = dir.join("keys").join("live-share.key");
    let made = Identity::load_or_create(&path).expect("create");
    let read = Identity::load_or_create(&path).expect("load");
    assert_eq!(made.id(), read.id());
    std::fs::write(&path, b"short").expect("write");
    assert!(Identity::load_or_create(&path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The session's next [`ShareEvent::Link`], skipping other events.
fn link(session: &Session) -> (PeerId, bool) {
    let events = session.events();
    smol::block_on(smol::future::or(
        async {
            loop {
                match events.recv().await {
                    Ok(ShareEvent::Link { peer, direct, .. }) => return (peer, direct),
                    Ok(_) => {}
                    Err(_) => panic!("{}: the session ended", session.me().name),
                }
            }
        },
        async {
            smol::Timer::after(Duration::from_secs(20)).await;
            panic!("{}: no ping in 20 s", session.me().name)
        },
    ))
}

#[test]
fn pings_report_the_link() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    assert_eq!(link(&ann), (host.me().id.clone(), true));
    assert_eq!(link(&host), (ann.me().id.clone(), true));
    host.end();
}

/// A raw frame of `len` bytes that starts with `index`.
fn numbered(index: u32, len: usize) -> Bytes {
    let mut bytes = vec![0; 4 + len];
    bytes[..4].copy_from_slice(&(len as u32).to_be_bytes());
    bytes[4..8].copy_from_slice(&index.to_be_bytes());
    bytes.into()
}

fn index(body: &[u8]) -> u32 {
    u32::from_be_bytes(body[..4].try_into().expect("numbered frame"))
}

#[test]
fn a_peer_that_stops_reading_doesnt_pile_up() {
    net::RUNTIME.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), stalled_peer()).await.expect("finished in time");
    });
}

/// What the stalled peer test lets a wire hold: the caps work the same at any
/// size, and a slow machine moves the full ones' hundred-odd MiB through
/// QUIC (both ends in this debug build) in more than the test's 30 s.
const CONTROL_HELD: usize = 1 << 20;
const BULK_HELD: usize = 4 << 20;

async fn stalled_peer() {
    let ours = net::bind(&Identity::generate(), Network::Local, false).await.expect("bind");
    let peer = net::bind(&Identity::generate(), Network::Local, true).await.expect("bind");
    let addr = net::ticket(&peer, Network::Local).await.endpoint_addr().clone();
    let (conn, theirs) = tokio::join!(ours.connect(addr, ALPN), async { peer.accept().await.expect("incoming").await });
    let (conn, theirs) = (conn.expect("connect"), theirs.expect("accept"));
    let (send, recv) = conn.open_bi().await.expect("open");
    let (net_tx, _net_rx) = mpsc::unbounded_channel();
    let wire = Wire::new(1, PeerId::of(peer.id()), conn, send, recv, &net_tx).capped(CONTROL_HELD, BULK_HELD);

    // The peer isn't reading: frames are taken up to the cap, then dropped.
    let sent = (0..1000).take_while(|&i| wire.send(numbered(i, 64 << 10))).count();
    assert!(sent < 1000, "the control queue took 62.5 MiB");
    assert!(wire.queued().0 <= CONTROL_HELD);
    // Once it reads, it gets everything that was taken, in order, and the
    // queue is empty again.
    let (_, mut recv) = theirs.accept_bi().await.expect("control stream");
    for i in 0..sent as u32 {
        let body = frame::read_raw(&mut recv, CONTROL_CAP).await.expect("read").expect("frame");
        assert_eq!(index(&body), i);
    }
    assert_eq!(wire.queued().0, 0);
    assert!(wire.send(numbered(7777, 16)));
    let body = frame::read_raw(&mut recv, CONTROL_CAP).await.expect("read").expect("frame");
    assert_eq!(index(&body), 7777);

    // The same for bulk payloads.
    let sent = (0..1000).take_while(|&i| wire.send_bulk(numbered(i, 128 << 10))).count();
    assert!(sent < 1000, "bulk took 125 MiB");
    assert!(wire.queued().1 <= BULK_HELD);
    let mut got = Vec::new();
    for _ in 0..sent {
        let mut stream = theirs.accept_uni().await.expect("bulk stream");
        let body = frame::read_raw(&mut stream, BULK_CAP).await.expect("read").expect("frame");
        got.push(index(&body));
        assert!(frame::read_raw(&mut stream, BULK_CAP).await.expect("read").is_none());
    }
    got.sort_unstable();
    assert_eq!(got, (0..sent as u32).collect::<Vec<_>>());
    assert_eq!(wire.queued().1, 0);
    drop(wire.close(None));
}

#[test]
fn backlog_keeps_the_newest_within_its_cap() {
    let mut backlog = Backlog::default();
    let frame = numbered(0, 256 << 10);
    for _ in 0..100 {
        backlog.push(frame.clone());
    }
    assert!(backlog.bytes() <= 8 << 20);
    assert!(backlog.bytes() > (8 << 20) - frame.len());
}

#[test]
fn doves_creating_the_key_at_once_agree() {
    let dir = std::env::temp_dir().join(format!("dove-share-race-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("keys").join("live-share.key");
    let start = Arc::new(Barrier::new(8));
    let racers: Vec<_> = (0..8)
        .map(|_| {
            let (path, start) = (path.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                Identity::load_or_create(&path).expect("load_or_create").id()
            })
        })
        .collect();
    let ids: Vec<PeerId> = racers.into_iter().map(|racer| racer.join().expect("racer")).collect();
    let saved = Identity::load_or_create(&path).expect("load").id();
    assert!(ids.iter().all(|id| id == &saved), "{ids:?} vs {saved}");
    // A key that's there stays; no temporary files are left behind.
    assert_eq!(write_key(&path, &[0; 32]).expect_err("exists").kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(Identity::load_or_create(&path).expect("load").id(), saved);
    assert_eq!(std::fs::read_dir(path.parent().expect("dir")).expect("list").count(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_guest_lost_for_good_asks_again() {
    use std::str::FromStr as _;

    use iroh_tickets::endpoint::EndpointTicket;

    let host = host();
    let identity = Identity::generate();
    let ticket = parse_link(&host.link().expect("link")).expect("ticket");
    let addr = iroh::EndpointAddr::from(EndpointTicket::from_str(&ticket).expect("ticket"));

    // A guest that is let in, then vanishes without a bye and never comes back.
    let (endpoint, conn, _send, _recv) = net::RUNTIME.block_on(async {
        let endpoint = net::bind(&identity, Network::Local, false).await.expect("bind");
        let conn = endpoint.connect(addr, ALPN).await.expect("connect");
        let (mut send, recv) = conn.open_bi().await.expect("open");
        let hello = frame::encode(&Frame::Hello {
            protocol: PROTOCOL,
            info: PeerInfo { id: identity.id(), name: "Ghost".into(), version: "test".into() },
        })
        .expect("hello");
        send.write_all(&hello).await.expect("hello sent");
        (endpoint, conn, send, recv)
    });
    assert!(matches!(next(&host), ShareEvent::JoinRequest(_)));
    host.admit(&identity.id(), true);
    assert!(matches!(next(&host), ShareEvent::PeerJoined(_)));

    drop((_send, _recv));
    conn.close(0u32.into(), b"gone");
    // The host holds the guest for its reconnect window, then drops it.
    let events = host.events();
    let left = smol::block_on(smol::future::or(
        async {
            loop {
                match events.recv().await {
                    Ok(ShareEvent::PeerLeft { .. }) => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        },
        async {
            smol::Timer::after(Duration::from_secs(120)).await;
            false
        },
    ));
    assert!(left, "the host never dropped the lost guest");

    // Coming back after that is a new join: the host asks first.
    let again = Session::join(&identity, &host.link().expect("link"), info("Ghost"), Network::Local).expect("join");
    match next(&host) {
        ShareEvent::JoinRequest(who) => assert_eq!(who.id, identity.id()),
        other => panic!("expected a join request, got {other:?}"),
    }
    host.end();
    drop(again);
    drop(endpoint);
}
