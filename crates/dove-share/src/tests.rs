use std::str::FromStr as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use iroh_tickets::endpoint::EndpointTicket;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use crate::frame::{self, BULK_CAP, Bytes, CONTROL_CAP, Frame, GUEST_BULK_CAP, SENDER_STAMP_OVERHEAD};
use crate::guest::GuestTimeouts;
use crate::host::accept_with_slots;
use crate::net::{self, Backlog, Net, Wire};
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
    // Pre-serialized raw bulk (host to guest, guest to guest, and broadcast).
    let raw: Arc<[u8]> = serde_json::to_vec(&big).unwrap().into();
    host.send_bulk_raw(Some(&ann_id), raw.clone());
    assert_eq!(payload(&ann), (host_id.clone(), big.clone()));
    ann.send_bulk_raw(None, raw);
    assert_eq!(payload(&host), (ann_id.clone(), big.clone()));
    assert_eq!(payload(&bo), (ann_id.clone(), big.clone()));
    // A plain send larger than 1 MiB stays ordered on the control stream.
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

#[test]
fn control_queue_saturation_never_drops_membership_frames() {
    let host = host();
    let link = host.link().expect("link");
    let ticket = EndpointTicket::from_str(&parse_link(&link).expect("parse")).expect("ticket");
    let host_addr = iroh::EndpointAddr::from(ticket);

    let slow_ident = Identity::generate();
    let slow_id = slow_ident.id();
    let slow_info = PeerInfo { id: slow_id.clone(), name: "SlowGuest".into(), version: "test".into() };

    let (slow_ep, slow_conn, _slow_send, mut slow_recv) = net::RUNTIME.block_on(async {
        let ep = net::bind(&slow_ident, Network::Local, false).await.expect("bind");
        let conn = ep.connect(host_addr, ALPN).await.expect("connect");
        let (mut send, recv) = conn.open_bi().await.expect("open");
        let hello = frame::encode(&Frame::Hello { protocol: PROTOCOL, info: slow_info.clone() }).expect("hello");
        send.write_all(&hello).await.expect("write hello");
        (ep, conn, send, recv)
    });

    match next(&host) {
        ShareEvent::JoinRequest(who) => {
            assert_eq!(who.id, slow_id);
            host.admit(&who.id, true);
        }
        other => panic!("expected JoinRequest, got {other:?}"),
    }
    assert_eq!(next(&host), ShareEvent::PeerJoined(slow_info.clone()));

    net::RUNTIME.block_on(async {
        let welcome = tokio::time::timeout(Duration::from_secs(10), frame::read(&mut slow_recv, CONTROL_CAP))
            .await
            .expect("welcome timeout")
            .expect("welcome read")
            .expect("welcome frame");
        assert!(matches!(welcome, Frame::Welcome { .. }), "expected Welcome, got {welcome:?}");
    });

    // Saturate SlowGuest's outbound user-payload queue beyond CONTROL_QUEUE_CAP
    // (16 MiB) and pack any remaining slack with tiny payloads smaller than a
    // membership frame.
    const BIG_COUNT: usize = 40;
    const SMALL_COUNT: usize = 8_000;
    let chunk = "A".repeat(700 * 1024);
    for i in 0..BIG_COUNT {
        host.send(Some(&slow_id), json!({ "seq": i, "pad": chunk }));
    }
    for i in 0..SMALL_COUNT {
        host.send(None, json!(i));
    }
    std::thread::sleep(Duration::from_millis(400));

    // While the payload queue is saturated, Guest 2 joins and leaves.
    let g2 = Session::join(&Identity::generate(), &link, info("Guest Two"), Network::Local).expect("join g2");
    let g2_id = g2.me().id.clone();
    match next(&host) {
        ShareEvent::JoinRequest(who) => {
            assert_eq!(who.id, g2_id);
            host.admit(&who.id, true);
        }
        other => panic!("expected JoinRequest for g2, got {other:?}"),
    }
    match next(&g2) {
        ShareEvent::Admitted { peers, .. } => assert_eq!(peers.len(), 1),
        other => panic!("expected Admitted for g2, got {other:?}"),
    }
    assert_eq!(next(&host), ShareEvent::PeerJoined(g2.me().clone()));
    g2.end();
    assert!(matches!(next(&g2), ShareEvent::Ended(_)));
    assert!(matches!(next(&host), ShareEvent::PeerLeft { peer, .. } if peer == g2_id));

    // Resume reading on SlowGuest; periodically send a sentinel until drained.
    let host_for_sentinel = host.clone();
    let slow_id_for_sentinel = slow_id.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let sentinel = std::thread::spawn(move || {
        let mut n = 0u64;
        while done_rx.try_recv().is_err() {
            host_for_sentinel.send(Some(&slow_id_for_sentinel), json!({ "sentinel": n }));
            n += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
    });

    let (recv_payloads, saw_joined, saw_left) = net::RUNTIME.block_on(async {
        let mut payloads = 0usize;
        let mut saw_joined = false;
        let mut saw_left = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(rem, frame::read(&mut slow_recv, BULK_CAP)).await {
                Ok(Ok(Some(Frame::Payload { payload, .. }))) => {
                    if payload.get("sentinel").is_some() {
                        break;
                    }
                    payloads += 1;
                }
                Ok(Ok(Some(Frame::PeerJoined { info }))) if info.id == g2_id => saw_joined = true,
                Ok(Ok(Some(Frame::PeerLeft { peer, .. }))) if peer == g2_id => saw_left = true,
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
            }
        }
        (payloads, saw_joined, saw_left)
    });

    let _ = done_tx.send(());
    let _ = sentinel.join();
    net::RUNTIME.block_on(async {
        slow_conn.close(0u32.into(), b"done");
        slow_ep.close().await;
    });
    host.end();

    assert!(recv_payloads < BIG_COUNT + SMALL_COUNT, "expected payload saturation to drop excess payloads");
    assert!(saw_joined, "PeerJoined was dropped under payload queue saturation");
    assert!(saw_left, "PeerLeft was dropped under payload queue saturation");
}

#[test]
fn large_send_preserves_order_and_backlogs_while_offline() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    let (host_id, ann_id, bo_id) = (host.me().id.clone(), ann.me().id.clone(), bo.me().id.clone());

    let big_pad = "Z".repeat(1_500_000);
    const ROUNDS: usize = 8;

    let check_pair = |label: &str, sender: &Session, to: &PeerId, receiver: &Session| {
        for r in 0..ROUNDS {
            sender.send(Some(to), json!({ "round": r, "seq": 1, "pad": big_pad }));
            sender.send(Some(to), json!({ "round": r, "seq": 2, "pad": "tiny-100b" }));

            let (from1, p1) = payload(receiver);
            let (from2, p2) = payload(receiver);
            assert_eq!(from1, sender.me().id, "{label} round {r}");
            assert_eq!(from2, sender.me().id, "{label} round {r}");
            assert_eq!(p1["round"], json!(r), "{label} round {r}");
            assert_eq!(p2["round"], json!(r), "{label} round {r}");
            assert_eq!(p1["seq"], json!(1), "{label} round {r}: small payload overtook 1.5 MiB payload");
            assert_eq!(p2["seq"], json!(2), "{label} round {r}: wrong second payload");
        }
    };

    check_pair("host->guest", &host, &ann_id, &ann);
    check_pair("guest->guest", &ann, &bo_id, &bo);

    // Sending a 1.5 MiB payload followed by a small one while offline must
    // backlog both and deliver them in order once reconnected.
    ann.drop_connection();
    ann.send(Some(&host_id), json!({ "offline": "large", "pad": big_pad }));
    ann.send(Some(&host_id), json!({ "offline": "small" }));

    assert!(matches!(next(&ann), ShareEvent::Admitted { .. }));
    assert!(matches!(next(&host), ShareEvent::PeerJoined(who) if who.id == ann_id));

    let (f1, m1) = payload(&host);
    let (f2, m2) = payload(&host);
    assert_eq!(f1, ann_id);
    assert_eq!(f2, ann_id);
    assert_eq!(m1["offline"], json!("large"));
    assert_eq!(m2["offline"], json!("small"));

    host.end();
}

#[test]
fn pending_guest_cannot_exceed_pre_admission_frame_cap() {
    let host = host();
    let link = host.link().expect("link");
    let addr = iroh::EndpointAddr::from(EndpointTicket::from_str(&parse_link(&link).expect("parse")).expect("ticket"));
    let ident = Identity::generate();

    let (ep, conn, mut send, _recv) = net::RUNTIME.block_on(async {
        let ep = net::bind(&ident, Network::Local, false).await.expect("bind");
        let conn = ep.connect(addr, ALPN).await.expect("connect");
        let (mut send, recv) = conn.open_bi().await.expect("open");
        let hello = frame::encode(&Frame::Hello {
            protocol: PROTOCOL,
            info: PeerInfo { id: ident.id(), name: "Pending".into(), version: "test".into() },
        })
        .expect("hello");
        send.write_all(&hello).await.expect("write hello");
        (ep, conn, send, recv)
    });

    assert!(matches!(next(&host), ShareEvent::JoinRequest(who) if who.id == ident.id()));

    // Before the host admits this peer, sending a >1 MiB frame on the control
    // stream must fail the pre-admission cap and drop the pending request.
    net::RUNTIME.block_on(async {
        let oversize = numbered(1, CONTROL_CAP + 64);
        let _ = send.write_all(&oversize).await;
    });

    assert!(matches!(next(&host), ShareEvent::PeerLeft { peer, .. } if peer == ident.id()));
    net::RUNTIME.block_on(async {
        conn.close(0u32.into(), b"done");
        ep.close().await;
    });
    host.end();
}

#[test]
fn handshake_semaphore_bounds_concurrent_connections() {
    net::RUNTIME.block_on(async {
        tokio::time::timeout(Duration::from_secs(20), async {
            let server_ident = Identity::generate();
            let server = net::bind(&server_ident, Network::Local, true).await.expect("bind server");
            let addr = net::ticket(&server, Network::Local).await.endpoint_addr().clone();
            let (net_tx, mut net_rx) = mpsc::unbounded_channel();
            let slots = Arc::new(Semaphore::new(2));
            let acceptor = tokio::spawn(accept_with_slots(server.clone(), net_tx, slots.clone()));

            // Open 2 connections that hold handshake permits by not sending Hello.
            let mut stalled = Vec::new();
            for _ in 0..2 {
                let ep = net::bind(&Identity::generate(), Network::Local, false).await.expect("bind");
                let conn = ep.connect(addr.clone(), ALPN).await.expect("connect stalled");
                let (send, recv) = conn.open_bi().await.expect("open_bi stalled");
                stalled.push((ep, conn, send, recv));
            }
            // Wait for both handshakes to acquire their permits.
            tokio::time::timeout(Duration::from_secs(5), async {
                while slots.available_permits() > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("stalled handshakes acquired both permits");

            // A 3rd concurrent connection must be refused immediately while both
            // handshake permits are occupied.
            let third_ep = net::bind(&Identity::generate(), Network::Local, false).await.expect("bind 3rd");
            let third_res = tokio::time::timeout(Duration::from_secs(5), third_ep.connect(addr.clone(), ALPN)).await;
            assert!(
                matches!(third_res, Ok(Err(_))),
                "expected 3rd connection to be refused while 2 handshakes occupy the semaphore, got {third_res:?}"
            );
            third_ep.close().await;

            // Release one stalled connection so a permit frees up.
            let (ep0, conn0, send0, recv0) = stalled.remove(0);
            drop((send0, recv0));
            conn0.close(0u32.into(), b"release");
            ep0.close().await;
            tokio::time::timeout(Duration::from_secs(5), async {
                while slots.available_permits() == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("released handshake freed a permit");

            // Now a valid connection completes its handshake and delivers Net::Hello.
            let ok_ident = Identity::generate();
            let ok_ep = net::bind(&ok_ident, Network::Local, false).await.expect("bind ok");
            let ok_conn = ok_ep.connect(addr, ALPN).await.expect("connect ok");
            let (mut ok_send, _ok_recv) = ok_conn.open_bi().await.expect("open_bi ok");
            let hello = frame::encode(&Frame::Hello {
                protocol: PROTOCOL,
                info: PeerInfo { id: ok_ident.id(), name: "Allowed".into(), version: "test".into() },
            })
            .expect("hello");
            ok_send.write_all(&hello).await.expect("write hello");

            match tokio::time::timeout(Duration::from_secs(5), net_rx.recv()).await {
                Ok(Some(Net::Hello { info, .. })) => assert_eq!(info.id, ok_ident.id()),
                Ok(Some(_)) => panic!("expected Net::Hello after semaphore slot freed"),
                Ok(None) => panic!("net channel closed before Net::Hello"),
                Err(_) => panic!("timed out waiting for Net::Hello after semaphore slot freed"),
            }

            acceptor.abort();
            ok_conn.close(0u32.into(), b"done");
            ok_ep.close().await;
            for (ep, conn, _, _) in stalled {
                conn.close(0u32.into(), b"done");
                ep.close().await;
            }
            server.close().await;
        })
        .await
        .expect("handshake semaphore test finished in time");
    });
}

#[test]
fn guest_welcome_timeout_ends_stalled_initial_join() {
    let host_ident = Identity::generate();
    let (server, link, hold_rx) = net::RUNTIME.block_on(async {
        let server = net::bind(&host_ident, Network::Local, true).await.expect("bind fake host");
        let ticket = net::ticket(&server, Network::Local).await;
        let (tx, rx) = mpsc::unbounded_channel();
        let server_task = server.clone();
        tokio::spawn(async move {
            if let Some(incoming) = server_task.accept().await
                && let Ok(conn) = incoming.await
                && let Ok((send, mut recv)) = conn.accept_bi().await
            {
                let _ = frame::read_raw(&mut recv, CONTROL_CAP).await;
                // Keep the connection open without ever sending Welcome or Denied.
                let _ = tx.send((conn, send, recv));
            }
        });
        (server, format!("dove://join/{ticket}"), rx)
    });

    let timeouts = GuestTimeouts { join_welcome: Duration::from_millis(300), tick: Duration::from_millis(50), ..GuestTimeouts::default() };
    let guest = Session::join_with_timeouts(&Identity::generate(), &link, info("Waiter"), Network::Local, timeouts).expect("join");

    let started = Instant::now();
    match next(&guest) {
        ShareEvent::Ended(reason) => {
            assert!(reason.contains("didn't answer in time"), "unexpected end reason: {reason}");
        }
        other => panic!("expected Ended after welcome timeout, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(5), "welcome timeout took too long: {:?}", started.elapsed());

    drop(hold_rx);
    net::RUNTIME.block_on(server.close());
}

#[test]
fn guest_reconnect_window_is_bounded_across_failed_attempts() {
    let host_ident = Identity::generate();
    let host_info = PeerInfo { id: host_ident.id(), name: "FlakyHost".into(), version: "test".into() };
    let reconnect_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_bg = reconnect_attempts.clone();

    let (server, link, server_task) = net::RUNTIME.block_on(async {
        let server = net::bind(&host_ident, Network::Local, true).await.expect("bind flaky host");
        let ticket = net::ticket(&server, Network::Local).await;
        let server_bg = server.clone();
        let task = tokio::spawn(async move {
            // Connection 0: admit the guest, then abruptly drop the connection.
            let incoming = server_bg.accept().await.expect("initial incoming");
            let conn = incoming.await.expect("initial conn");
            let (mut send, mut recv) = conn.accept_bi().await.expect("initial bi");
            let _ = frame::read_raw(&mut recv, CONTROL_CAP).await;
            let welcome = frame::encode(&Frame::Welcome { host: host_info, peers: Vec::new() }).expect("welcome");
            send.write_all(&welcome).await.expect("write welcome");
            tokio::time::sleep(Duration::from_millis(100)).await;
            conn.close(1u32.into(), b"network-drop");

            // Subsequent reconnect attempts: alternate between immediate drops
            // and stalled connections that never send Welcome.
            let mut held = Vec::new();
            while let Some(incoming) = server_bg.accept().await {
                if let Ok(conn) = incoming.await
                    && let Ok((send, mut recv)) = conn.accept_bi().await
                {
                    let n = attempts_bg.fetch_add(1, Ordering::SeqCst);
                    let _ = frame::read_raw(&mut recv, CONTROL_CAP).await;
                    if n.is_multiple_of(2) {
                        // Drop right after Hello without sending Welcome.
                        conn.close(1u32.into(), b"flaky-drop");
                    } else {
                        // Stall without Welcome to exercise the welcome timeout.
                        held.push((conn, send, recv));
                    }
                }
            }
        });
        (server, format!("dove://join/{ticket}"), task)
    });

    let timeouts = GuestTimeouts {
        reconnect_window: Duration::from_millis(900),
        join_welcome: Duration::from_millis(250),
        retry_pause: Duration::from_millis(50),
        tick: Duration::from_millis(50),
        ..GuestTimeouts::default()
    };
    let guest = Session::join_with_timeouts(&Identity::generate(), &link, info("Resilient"), Network::Local, timeouts).expect("join");

    assert!(matches!(next(&guest), ShareEvent::Admitted { .. }));
    let drop_started = Instant::now();
    match next(&guest) {
        ShareEvent::Ended(reason) => {
            assert!(reason.contains("Lost the connection to the host"), "unexpected end reason: {reason}");
        }
        other => panic!("expected Ended after bounded reconnect window, got {other:?}"),
    }
    let elapsed = drop_started.elapsed();
    let seen_attempts = reconnect_attempts.load(Ordering::SeqCst);
    assert!(seen_attempts >= 2, "expected multiple failed reconnect attempts, saw {seen_attempts}");
    assert!(elapsed < Duration::from_secs(10), "offline reconnect window was not bounded: elapsed={elapsed:?}, attempts={seen_attempts}");

    server_task.abort();
    net::RUNTIME.block_on(server.close());
}

#[test]
fn guest_slow_approval_on_reconnect_is_not_cut_short() {
    let host_ident = Identity::generate();
    let host_info = PeerInfo { id: host_ident.id(), name: "SlowHost".into(), version: "test".into() };
    let host_bg = host_info.clone();
    // Connections the guest opened while the host was still deciding on the reconnect.
    let extra = Arc::new(AtomicUsize::new(0));
    let extra_bg = extra.clone();

    let (server, link, server_task) = net::RUNTIME.block_on(async {
        let server = net::bind(&host_ident, Network::Local, true).await.expect("bind slow host");
        let ticket = net::ticket(&server, Network::Local).await;
        let server_bg = server.clone();
        let task = tokio::spawn(async move {
            // Connection 0: admit the guest, then drop the connection.
            let incoming = server_bg.accept().await.expect("initial incoming");
            let conn = incoming.await.expect("initial conn");
            let (mut send, mut recv) = conn.accept_bi().await.expect("initial bi");
            let _ = frame::read_raw(&mut recv, CONTROL_CAP).await;
            let welcome = frame::encode(&Frame::Welcome { host: host_bg.clone(), peers: Vec::new() }).expect("welcome");
            send.write_all(&welcome).await.expect("write welcome");
            tokio::time::sleep(Duration::from_millis(100)).await;
            conn.close(1u32.into(), b"network-drop");

            // The reconnect: the host takes a while to approve it, then welcomes.
            let incoming = server_bg.accept().await.expect("reconnect incoming");
            let conn = incoming.await.expect("reconnect conn");
            let (mut send, mut recv) = conn.accept_bi().await.expect("reconnect bi");
            let _ = frame::read_raw(&mut recv, CONTROL_CAP).await;
            // While the approval is pending the guest must not send another request.
            if let Ok(Some(_)) = tokio::time::timeout(Duration::from_secs(3), server_bg.accept()).await {
                extra_bg.fetch_add(1, Ordering::SeqCst);
            }
            let welcome = frame::encode(&Frame::Welcome { host: host_bg, peers: Vec::new() }).expect("welcome");
            send.write_all(&welcome).await.expect("write late welcome");
            // Keep the connection open until the guest has read it.
            let _held = (conn, send, recv);
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        (server, format!("dove://join/{ticket}"), task)
    });

    // A window shorter than the approval: the wait must not be ended by it.
    let timeouts = GuestTimeouts {
        reconnect_window: Duration::from_secs(1),
        join_welcome: Duration::from_secs(20),
        retry_pause: Duration::from_millis(50),
        tick: Duration::from_millis(50),
        ..GuestTimeouts::default()
    };
    let guest = Session::join_with_timeouts(&Identity::generate(), &link, info("Sleeper"), Network::Local, timeouts).expect("join");

    assert!(matches!(next(&guest), ShareEvent::Admitted { .. }), "expected the first join to be admitted");
    match next(&guest) {
        ShareEvent::Admitted { .. } => {}
        other => panic!("expected Admitted after a slow approval on reconnect, got {other:?}"),
    }
    assert_eq!(extra.load(Ordering::SeqCst), 0, "the guest sent a second request while the host was deciding");

    server_task.abort();
    net::RUNTIME.block_on(server.close());
}

#[test]
fn end_and_wait_flushes_bye_immediately_for_guest_and_host() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    let bo_id = bo.me().id.clone();

    // Guest clean shutdown flushes Frame::Bye so host and sibling guest see PeerLeft immediately.
    let started = Instant::now();
    assert!(smol::block_on(bo.end_and_wait(Duration::from_secs(2))));
    assert!(started.elapsed() < Duration::from_secs(2), "guest shutdown took too long: {:?}", started.elapsed());
    assert!(matches!(next(&host), ShareEvent::PeerLeft { peer, .. } if peer == bo_id));
    assert!(matches!(next(&ann), ShareEvent::PeerLeft { peer, .. } if peer == bo_id));
    // Calling end_and_wait again on an already-ended session returns immediately.
    assert!(smol::block_on(bo.end_and_wait(Duration::from_millis(50))));

    // Host clean shutdown flushes Frame::Bye so remaining guest sees Ended immediately.
    let started = Instant::now();
    assert!(smol::block_on(host.end_and_wait(Duration::from_secs(2))));
    assert!(started.elapsed() < Duration::from_secs(2), "host shutdown took too long: {:?}", started.elapsed());
    match next(&ann) {
        ShareEvent::Ended(reason) => assert!(reason.contains("Hana ended the session"), "{reason}"),
        other => panic!("expected Ended after host clean shutdown, got {other:?}"),
    }
}

/// Constructs a `Value::String` whose unstamped (`from: None`) JSON frame body
/// for recipient `to` is exactly `guest_frame_len` bytes long.
fn sized_guest_string(to: Option<&PeerId>, guest_frame_len: usize, fill: char) -> Value {
    let empty_len = frame::encode_payload(None, to, &Value::String(String::new())).expect("empty encodes").len() - 4;
    let body_len = guest_frame_len.checked_sub(empty_len).expect("guest_frame_len >= envelope");
    Value::String(std::iter::repeat_n(fill, body_len).collect())
}

/// Constructs raw JSON string bytes (`"..."`) matching [`sized_guest_string`]
/// without running a debug-mode `serde_json` pass over 32 MiB.
fn sized_guest_raw_string(to: Option<&PeerId>, guest_frame_len: usize, fill: u8) -> Arc<[u8]> {
    let empty_len = frame::encode_payload(None, to, &Value::String(String::new())).expect("empty encodes").len() - 4;
    let body_len = guest_frame_len.checked_sub(empty_len).expect("guest_frame_len >= envelope");
    let mut raw = vec![fill; body_len + 2];
    raw[0] = b'"';
    raw[body_len + 1] = b'"';
    raw.into()
}

fn assert_sized_string(got: &(PeerId, Value), expected_from: &PeerId, expected_len: usize, expected_byte: u8, label: &str) {
    assert_eq!(&got.0, expected_from, "{label}: wrong sender");
    let text = got.1.as_str().unwrap_or_else(|| panic!("{label}: expected string payload"));
    assert_eq!(text.len(), expected_len, "{label}: wrong string length");
    assert_eq!(text.as_bytes().first().copied(), Some(expected_byte), "{label}: wrong first byte");
    assert_eq!(text.as_bytes().last().copied(), Some(expected_byte), "{label}: wrong last byte");
}

#[test]
fn guest_boundary_frames_never_diverge_between_host_and_guests() {
    let host = host();
    let ann = join(&host, "Ann", &[]);
    let bo = join(&host, "Bo", &[&ann]);
    let (ann_id, bo_id) = (ann.me().id.clone(), bo.me().id.clone());

    assert_eq!(BULK_CAP - GUEST_BULK_CAP, SENDER_STAMP_OVERHEAD);

    // 1. Exact GUEST_BULK_CAP broadcast: host stamps +62 bytes (landing on exact
    //    BULK_CAP) and delivers identically to both Host and Bo across send,
    //    send_bulk, and send_bulk_raw.
    let exact_bulk = sized_guest_string(None, GUEST_BULK_CAP, 'a');
    let exact_len = exact_bulk.as_str().unwrap().len();
    let exact_raw = sized_guest_raw_string(None, GUEST_BULK_CAP, b'r');

    ann.send_bulk(None, exact_bulk);
    assert_sized_string(&payload(&host), &ann_id, exact_len, b'a', "host exact send_bulk");
    assert_sized_string(&payload(&bo), &ann_id, exact_len, b'a', "bo exact send_bulk");

    ann.send_bulk_raw(None, exact_raw);
    assert_sized_string(&payload(&host), &ann_id, exact_len, b'r', "host exact send_bulk_raw");
    assert_sized_string(&payload(&bo), &ann_id, exact_len, b'r', "bo exact send_bulk_raw");

    let exact_ctrl = sized_guest_string(None, GUEST_BULK_CAP, 'c');
    ann.send(None, exact_ctrl);
    assert_sized_string(&payload(&host), &ann_id, exact_len, b'c', "host exact send");
    assert_sized_string(&payload(&bo), &ann_id, exact_len, b'c', "bo exact send");

    // 2. Exact GUEST_BULK_CAP guest-to-guest unicast: reaches Bo without truncation.
    let exact_unicast = sized_guest_string(Some(&bo_id), GUEST_BULK_CAP, 'u');
    let unicast_len = exact_unicast.as_str().unwrap().len();
    ann.send_bulk(Some(&bo_id), exact_unicast);
    assert_sized_string(&payload(&bo), &ann_id, unicast_len, b'u', "bo exact unicast send_bulk");

    // 3. Lengths in (GUEST_BULK_CAP, BULK_CAP] (previously accepted by guest and
    //    delivered to Host while silently dropped for Bo): rejected cleanly on
    //    the guest for send, send_bulk, and send_bulk_raw with zero partial delivery.
    let over_one = sized_guest_string(None, GUEST_BULK_CAP + 1, 'x');
    ann.send(None, over_one.clone());
    ann.send_bulk(None, over_one);
    ann.send_bulk_raw(None, sized_guest_raw_string(None, GUEST_BULK_CAP + 1, b'x'));
    ann.send_bulk_raw(None, sized_guest_raw_string(None, BULK_CAP, b'y'));
    ann.send(None, sized_guest_string(None, BULK_CAP, 'y'));

    // Sentinels confirm neither Host nor Bo saw any of the oversized frames.
    ann.send(None, json!("sentinel-ctrl"));
    assert_eq!(payload(&host), (ann_id.clone(), json!("sentinel-ctrl")));
    assert_eq!(payload(&bo), (ann_id.clone(), json!("sentinel-ctrl")));

    ann.send_bulk(None, json!("sentinel-bulk"));
    assert_eq!(payload(&host), (ann_id.clone(), json!("sentinel-bulk")));
    assert_eq!(payload(&bo), (ann_id, json!("sentinel-bulk")));

    host.end();
}

/// Crafts a raw `from: None, to: None` payload frame bypassing `GUEST_BULK_CAP`
/// to simulate an older guest that checked only `len <= BULK_CAP`.
fn raw_legacy_broadcast(body_len: usize, fill: u8) -> Vec<u8> {
    let prefix = br#"{"t":"payload","from":null,"to":null,"payload":""#;
    let suffix = br#""}"#;
    let str_len = body_len - prefix.len() - suffix.len();
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.extend_from_slice(prefix);
    out.resize(4 + prefix.len() + str_len, fill);
    out.extend_from_slice(suffix);
    assert_eq!(out.len() - 4, body_len);
    out
}

#[test]
fn host_drops_legacy_guest_oversize_broadcast_atomically() {
    let host = host();
    let bo = join(&host, "Bo", &[]);
    let link = host.link().expect("link");
    let addr = iroh::EndpointAddr::from(EndpointTicket::from_str(&parse_link(&link).expect("parse")).expect("ticket"));

    let legacy_ident = Identity::generate();
    let legacy_id = legacy_ident.id();
    let legacy_info = PeerInfo { id: legacy_id.clone(), name: "Legacy".into(), version: "test".into() };

    let (ep, conn, mut send, mut recv) = net::RUNTIME.block_on(async {
        let ep = net::bind(&legacy_ident, Network::Local, false).await.expect("bind");
        let conn = ep.connect(addr, ALPN).await.expect("connect");
        let (mut send, recv) = conn.open_bi().await.expect("open_bi");
        let hello = frame::encode(&Frame::Hello { protocol: PROTOCOL, info: legacy_info.clone() }).expect("hello");
        send.write_all(&hello).await.expect("write hello");
        (ep, conn, send, recv)
    });

    match next(&host) {
        ShareEvent::JoinRequest(who) => {
            assert_eq!(who.id, legacy_id);
            host.admit(&who.id, true);
        }
        other => panic!("expected JoinRequest, got {other:?}"),
    }
    assert_eq!(next(&host), ShareEvent::PeerJoined(legacy_info.clone()));
    assert_eq!(next(&bo), ShareEvent::PeerJoined(legacy_info));

    net::RUNTIME.block_on(async {
        let welcome = tokio::time::timeout(Duration::from_secs(10), frame::read(&mut recv, CONTROL_CAP))
            .await
            .expect("welcome timeout")
            .expect("welcome read")
            .expect("welcome frame");
        assert!(matches!(welcome, Frame::Welcome { .. }), "expected Welcome, got {welcome:?}");
    });

    // Send a broadcast frame of length GUEST_BULK_CAP + 1 (<= BULK_CAP on the
    // guest->host wire, but BULK_CAP + 1 once host stamps `from`) over BOTH a
    // bulk uni-stream and the ordered control stream. The host must drop both
    // atomically so neither Host nor Bo receives them, while keeping the
    // connection healthy for subsequent frames.
    let oversize_bulk = raw_legacy_broadcast(GUEST_BULK_CAP + 1, b'b');
    let oversize_ctrl = raw_legacy_broadcast(GUEST_BULK_CAP + 1, b'c');
    let ctrl_sentinel = frame::encode_payload(None, None, &json!("after-legacy-ctrl")).expect("ctrl sentinel");
    let bulk_sentinel = frame::encode_payload(None, None, &json!("after-legacy-bulk")).expect("bulk sentinel");

    net::RUNTIME.block_on(async {
        let mut bulk_stream = conn.open_uni().await.expect("open_uni oversize");
        bulk_stream.write_all(&oversize_bulk).await.expect("write oversize bulk");
        bulk_stream.finish().expect("finish oversize bulk");
        let _ = tokio::time::timeout(Duration::from_secs(20), bulk_stream.stopped()).await;

        send.write_all(&oversize_ctrl).await.expect("write oversize ctrl");
        send.write_all(&ctrl_sentinel).await.expect("write ctrl sentinel");
    });

    assert_eq!(payload(&host), (legacy_id.clone(), json!("after-legacy-ctrl")));
    assert_eq!(payload(&bo), (legacy_id.clone(), json!("after-legacy-ctrl")));

    net::RUNTIME.block_on(async {
        let mut bulk_stream = conn.open_uni().await.expect("open_uni sentinel");
        bulk_stream.write_all(&bulk_sentinel).await.expect("write bulk sentinel");
        bulk_stream.finish().expect("finish bulk sentinel");
        let _ = tokio::time::timeout(Duration::from_secs(10), bulk_stream.stopped()).await;
    });

    assert_eq!(payload(&host), (legacy_id.clone(), json!("after-legacy-bulk")));
    assert_eq!(payload(&bo), (legacy_id, json!("after-legacy-bulk")));

    net::RUNTIME.block_on(async {
        conn.close(0u32.into(), b"done");
        ep.close().await;
    });
    host.end();
}
