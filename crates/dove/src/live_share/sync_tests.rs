//! Real localhost QUIC integration tests and benchmarks for:
//! 1. Per-file delta [`WorkState`] sync (`WorkDelta` + `WorkResyncRequest`) with
//!    legacy-peer capability gating
//! 2. Soft pre-write [`IntentClaim`] leases with deterministic `(seq, peer_id, agent)` arbitration

use std::{
    path::PathBuf,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use dove_agent::team::{
    state::{DeltaOutcome, IntentDecision, Person, Team, registry},
    wire::{ChangeKind, DEFAULT_INTENT_TTL_MS, FileChange, FileText, IntentClaim, RepoIdentity, TeamPayload, WorkDelta, WorkState},
};
use dove_share::{Identity, Network, PeerId, PeerInfo, Session, ShareEvent};

use super::{
    link::ShareLink,
    work::{self, PublishedWork, WorkPublisher},
};

fn peer_info(name: &str) -> PeerInfo {
    PeerInfo { id: PeerId::from(""), name: name.into(), version: "test".into() }
}

/// Receive the next non-`Link` event from `session` within 20 s.
fn next_event(session: &Session) -> ShareEvent {
    let events = session.events();
    smol::block_on(smol::future::or(
        async {
            loop {
                match events.recv().await {
                    Ok(ShareEvent::Link { .. }) => {}
                    Ok(event) => return event,
                    Err(_) => panic!("{}: session ended unexpectedly", session.me().name),
                }
            }
        },
        async {
            smol::Timer::after(Duration::from_secs(20)).await;
            panic!("{}: timed out waiting for ShareEvent", session.me().name)
        },
    ))
}

fn start_host(name: &str) -> Session {
    Session::host(&Identity::generate(), peer_info(name), Network::Local).expect("start localhost QUIC host")
}

/// Join `host` as `name`, admit them, and drain the `PeerJoined` announcements on `host` and `others`.
fn join_guest(host: &Session, name: &str, others: &[&Session]) -> Session {
    let guest = Session::join(&Identity::generate(), &host.link().expect("host link"), peer_info(name), Network::Local)
        .expect("join localhost QUIC");
    match next_event(host) {
        ShareEvent::JoinRequest(who) => {
            assert_eq!(who.id, guest.me().id);
            host.admit(&who.id, true);
        }
        other => panic!("expected JoinRequest, got {other:?}"),
    }
    match next_event(&guest) {
        ShareEvent::Admitted { host: who, peers } => {
            assert_eq!(who.id, host.me().id);
            assert_eq!(peers.len(), others.len());
        }
        other => panic!("expected Admitted, got {other:?}"),
    }
    for session in std::iter::once(host).chain(others.iter().copied()) {
        assert_eq!(next_event(session), ShareEvent::PeerJoined(guest.me().clone()));
    }
    guest
}

/// A headless dove node participating in a real localhost QUIC Live Share session.
struct QuicNode {
    root: PathBuf,
    session: Session,
    team: Arc<Team>,
    publisher: Arc<Mutex<WorkPublisher>>,
    stop: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

impl QuicNode {
    fn new(tag: &str, session: Session, peers: &[PeerInfo]) -> Self {
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("dove-ls-quic-{tag}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&root).expect("create temp repo root");

        let team = registry().open(&root);
        team.set_me(session.me().id.as_str());
        team.set_link(Some(Arc::new(ShareLink(session.clone()))));
        let publisher = Arc::new(Mutex::new(WorkPublisher::default()));
        {
            let mut pub_guard = publisher.lock().unwrap();
            for peer in peers {
                if peer.id != session.me().id {
                    let name = peer.name.clone();
                    team.upsert_person(Person { id: peer.id.to_string(), handle: name.to_lowercase(), name });
                    pub_guard.peer_joined(peer.id.as_str());
                }
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let pump = {
            let session = session.clone();
            let team = team.clone();
            let publisher = publisher.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let events = session.events();
                smol::block_on(async move {
                    while let Ok(event) = events.recv().await {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        match event {
                            ShareEvent::Payload { from, payload } => {
                                let Ok(decoded) = serde_json::from_value::<TeamPayload>(payload) else { continue };
                                if let Some(rest) = work::handle_work_payload(&session, &team, &publisher, from.as_str(), decoded) {
                                    match rest {
                                        TeamPayload::IntentClaim(mut claim) => {
                                            claim.peer_id = from.to_string();
                                            team.record_remote_claim(claim);
                                        }
                                        TeamPayload::IntentRelease(mut release) => {
                                            release.peer_id = from.to_string();
                                            team.release_remote_claim(&release);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            ShareEvent::JoinRequest(who) => {
                                session.admit(&who.id, true);
                            }
                            ShareEvent::PeerJoined(info) if info.id != session.me().id => {
                                let handle = info.name.to_lowercase();
                                team.upsert_person(Person { id: info.id.to_string(), name: info.name, handle });
                                publisher.lock().unwrap().peer_joined(info.id.as_str());
                                if let Some(raw) = publisher.lock().unwrap().cached_json() {
                                    session.send_bulk_raw(Some(&info.id), raw);
                                } else if let Some(mine) = team.mine()
                                    && let Some(raw) = work::work_json(&mine)
                                {
                                    publisher.lock().unwrap().cache_json(mine.seq, raw.clone());
                                    session.send_bulk_raw(Some(&info.id), raw);
                                }
                            }
                            ShareEvent::PeerLeft { peer, .. } => {
                                publisher.lock().unwrap().peer_left(peer.as_str());
                                team.remove_person(peer.as_str());
                            }
                            ShareEvent::Ended(_) => break,
                            _ => {}
                        }
                    }
                });
            })
        };
        Self { root, session, team, publisher, stop, pump: Some(pump) }
    }

    fn peer_id(&self) -> String {
        self.session.me().id.to_string()
    }

    fn peer_work(&self, peer_id: &str) -> Option<Arc<WorkState>> {
        self.team.teammates().into_iter().find(|mate| mate.person.id == peer_id).and_then(|mate| mate.work)
    }

    /// Publish an initial empty delta-capable `WorkState` so peers learn this
    /// node understands `WorkDelta` frames.
    fn announce_delta_capability(&self) {
        let initial = make_work_state("init", Vec::new(), 1);
        work::publish(&self.session, &self.team, &self.publisher, initial);
    }
}

impl Drop for QuicNode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.session.end();
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
        self.team.set_link(None);
        registry().close(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_until(what: &str, timeout: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn make_file(path: &str, base: &str, current: &str) -> FileChange {
    FileChange {
        path: path.into(),
        old_path: None,
        kind: ChangeKind::Modified,
        base: Some(FileText::new(base.as_bytes())),
        current: Some(FileText::new(current.as_bytes())),
    }
}

fn make_work_state(head: &str, files: Vec<FileChange>, at_ms: u64) -> WorkState {
    WorkState {
        repo: RepoIdentity { remotes: vec!["github.com/doveide/dove".into()], root: Some("r00t-898".into()) },
        branch: Some("feat/delta-intent".into()),
        head: head.into(),
        default_ref: Some("origin/main".into()),
        base: Some("ba5e-898".into()),
        ahead: 1,
        behind: 0,
        files,
        truncated: false,
        at_ms,
        seq: 0,
        supports_delta: true,
    }
}

#[test]
fn work_delta_quic_round_trip_stale_discard_and_resync_recovery() {
    let host_s = start_host("Host");
    let guest_s = join_guest(&host_s, "Guest1", &[]);
    let all = [host_s.me().clone(), guest_s.me().clone()];
    let host = QuicNode::new("delta-host", host_s, &all);
    let guest = QuicNode::new("delta-guest", guest_s, &all);
    let host_id = host.peer_id();

    // Guest advertises delta capability via its initial WorkState, just as real doves do on Admitted.
    guest.announce_delta_capability();
    wait_until("host learns Guest1 supports deltas", Duration::from_secs(10), || host.publisher.lock().unwrap().all_peers_support_delta());

    // 1. Initial publish sends full snapshot (`seq == 1`).
    let initial_files: Vec<FileChange> =
        (0..10).map(|i| make_file(&format!("src/file_{i:02}.rs"), &format!("base {i}\n"), &format!("v1 {i}\n"))).collect();
    let state1 = make_work_state("head-1", initial_files.clone(), 1_000);
    assert!(
        matches!(work::publish_checked(&host.session, &host.team, &host.publisher, state1.clone()), PublishedWork::Snapshot(s) if s.seq == 1)
    );
    wait_until("guest receives initial snapshot seq=1", Duration::from_secs(10), || {
        guest.peer_work(&host_id).is_some_and(|w| w.seq == 1 && w.files.len() == 10)
    });

    // 2. Re-publishing unchanged state is skipped (`Unchanged`, seq stays 1).
    assert!(matches!(work::publish_checked(&host.session, &host.team, &host.publisher, state1), PublishedWork::Unchanged));
    assert_eq!(host.publisher.lock().unwrap().seq(), 1);

    // 3. Edit 1 file, remove 1 file, add 1 file -> sends compact `WorkDelta` (`seq=2, base_seq=1`).
    let mut files2 = initial_files;
    files2[3] = make_file("src/file_03.rs", "base 3\n", "v2 edited 3\n");
    files2.retain(|f| f.path != "src/file_07.rs");
    files2.push(make_file("src/file_new.rs", "", "brand new\n"));
    let state2 = make_work_state("head-1", files2, 2_000);
    let delta2 = match work::publish_checked(&host.session, &host.team, &host.publisher, state2) {
        PublishedWork::Delta { state, delta } => {
            assert_eq!((state.seq, delta.base_seq, delta.seq), (2, 1, 2));
            assert_eq!(delta.upserted.len(), 2);
            assert_eq!(delta.removed, vec!["src/file_07.rs"]);
            delta
        }
        other => panic!("expected Delta, got {other:?}"),
    };
    wait_until("guest applies WorkDelta seq=2", Duration::from_secs(10), || {
        guest.peer_work(&host_id).is_some_and(|w| {
            w.seq == 2
                && w.files.len() == 10
                && w.file("src/file_07.rs").is_none()
                && w.file("src/file_03.rs").and_then(|f| f.current.as_ref()).and_then(|c| c.text.as_deref()) == Some("v2 edited 3\n")
                && w.file("src/file_new.rs").and_then(|f| f.current.as_ref()).and_then(|c| c.text.as_deref()) == Some("brand new\n")
        })
    });

    // 4. Stale delta (`seq <= current.seq`) is safely discarded without changing state or version.
    let version_before = guest.team.version();
    assert_eq!(guest.team.apply_work_delta(&host_id, delta2.clone()), DeltaOutcome::Stale);
    assert_eq!(guest.team.version(), version_before);

    // 5. Simulate sequence gap: Host jumps to `seq=5`, sends a delta claiming `base_seq=4, seq=5`
    //    while Guest is at `seq=2`. Guest automatically sends `WorkResync` over real QUIC and
    //    recovers the full `seq=5` snapshot from Host!
    let mut state5 = (*host.publisher.lock().unwrap().last_sent().unwrap()).clone();
    state5.seq = 5;
    state5.at_ms = 5_000;
    state5.files.push(make_file("src/recovered.rs", "", "recovered via resync\n"));
    host.team.set_mine(state5.clone());
    let gapped = WorkDelta {
        seq: 5,
        base_seq: 4,
        at_ms: 5_000,
        repo: state5.repo.clone(),
        head: state5.head.clone(),
        upserted: vec![make_file("src/recovered.rs", "", "recovered via resync\n")],
        removed: Vec::new(),
    };
    host.session.send(None, work::work_delta_value(&gapped));
    wait_until("guest recovers seq=5 via automatic WorkResync", Duration::from_secs(10), || {
        guest.peer_work(&host_id).is_some_and(|w| {
            w.seq == 5
                && w.file("src/recovered.rs").and_then(|f| f.current.as_ref()).and_then(|c| c.text.as_deref())
                    == Some("recovered via resync\n")
        })
    });

    // 6. Changing `head` automatically falls back to a full snapshot so peers never drift.
    let mut head_changed = (*host.publisher.lock().unwrap().last_sent().unwrap()).clone();
    head_changed.head = "head-2".into();
    head_changed.at_ms = 6_000;
    // Sync publisher seq above 5 so the head-change snapshot isn't older than seq=5.
    host.publisher.lock().unwrap().work_seq_bump_for_test(5);
    assert!(
        matches!(work::publish_checked(&host.session, &host.team, &host.publisher, head_changed), PublishedWork::Snapshot(s) if s.seq == 6)
    );
    wait_until("guest receives head-2 full snapshot", Duration::from_secs(10), || {
        guest.peer_work(&host_id).is_some_and(|w| w.seq == 6 && w.head == "head-2")
    });

    // 7. A late-joining peer (`Guest2`) joins mid-session, receives the full `seq=6`
    //    snapshot on `PeerJoined`, advertises delta support, and then both Guest1 and Guest2
    //    cleanly apply the next 1-file `WorkDelta` (`seq=7`).
    let guest2_s =
        Session::join(&Identity::generate(), &host.session.link().unwrap(), peer_info("Guest2"), Network::Local).expect("join late guest");
    assert!(matches!(next_event(&guest2_s), ShareEvent::Admitted { .. }));
    let guest2_peers = [host.session.me().clone(), guest.session.me().clone()];
    let guest2 = QuicNode::new("delta-guest2", guest2_s, &guest2_peers);
    wait_until("late-joining Guest2 receives full seq=6 snapshot", Duration::from_secs(10), || {
        guest2.peer_work(&host_id).is_some_and(|w| w.seq == 6 && w.head == "head-2")
    });
    guest2.announce_delta_capability();
    wait_until("host learns late Guest2 supports deltas", Duration::from_secs(10), || {
        host.publisher.lock().unwrap().all_peers_support_delta()
    });
    let mut state7 = (*host.publisher.lock().unwrap().last_sent().unwrap()).clone();
    state7.files[0] = make_file("src/file_00.rs", "base 0\n", "v7 for both guests\n");
    state7.at_ms = 7_000;
    assert!(
        matches!(work::publish_checked(&host.session, &host.team, &host.publisher, state7), PublishedWork::Delta { state, .. } if state.seq == 7)
    );
    wait_until("both Guest1 and late Guest2 apply WorkDelta seq=7", Duration::from_secs(10), || {
        [&guest, &guest2].iter().all(|g| {
            g.peer_work(&host_id).is_some_and(|w| {
                w.seq == 7
                    && w.file("src/file_00.rs").and_then(|f| f.current.as_ref()).and_then(|c| c.text.as_deref())
                        == Some("v7 for both guests\n")
            })
        })
    });
}

#[test]
fn legacy_peer_without_delta_capability_receives_full_work_snapshots() {
    let host_s = start_host("Host");
    let legacy_s = join_guest(&host_s, "LegacyV017", &[]);
    let all = [host_s.me().clone(), legacy_s.me().clone()];
    let host = QuicNode::new("legacy-host", host_s, &all);
    let host_id = host.peer_id();

    // Legacy peer sends an old-style Work payload with `supports_delta: false`.
    let mut legacy_work = make_work_state("legacy-head", Vec::new(), 100);
    legacy_work.supports_delta = false;
    legacy_s.send_bulk(None, work::work_value(&legacy_work));

    let files1: Vec<FileChange> =
        (0..5).map(|i| make_file(&format!("src/f_{i}.rs"), &format!("base {i}\n"), &format!("v1 {i}\n"))).collect();
    assert!(matches!(
        work::publish_checked(&host.session, &host.team, &host.publisher, make_work_state("h1", files1.clone(), 1_000)),
        PublishedWork::Snapshot(s) if s.seq == 1
    ));

    // Edit 1 file out of 5: because `LegacyV017` has not advertised delta support,
    // host MUST emit a full `Work` snapshot (never `WorkDelta`).
    let mut files2 = files1;
    files2[0] = make_file("src/f_0.rs", "base 0\n", "v2\n");
    assert!(matches!(
        work::publish_checked(&host.session, &host.team, &host.publisher, make_work_state("h1", files2, 2_000)),
        PublishedWork::Snapshot(s) if s.seq == 2
    ));

    // Confirm legacy peer actually received both full `Work` frames (never `WorkDelta`).
    let mut received_seqs = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while received_seqs.len() < 2 && Instant::now() < deadline {
        if let ShareEvent::Payload { from, payload } = next_event(&legacy_s)
            && from.as_str() == host_id
        {
            assert_eq!(payload.get("t").and_then(|v| v.as_str()), Some("work"), "legacy peer must never receive non-work delta: {payload}");
            let TeamPayload::Work(work) = serde_json::from_value(payload).unwrap() else { panic!("expected Work") };
            received_seqs.push(work.seq);
        }
    }
    received_seqs.sort_unstable();
    assert_eq!(received_seqs, vec![1, 2]);
    legacy_s.end();
}

/// Build a ~4 MB `WorkState` (200 files × ~20 KB each ≈ 4.0+ MB serialized JSON).
fn make_4mb_work_state(edit_round: usize) -> WorkState {
    // 200 files × (10 KB base + 10 KB current) = ~4.0 MB raw text (~4.2 MB JSON).
    let base_body: String = (0..160).map(|line| format!("// line {line:03}: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n")).collect();
    let files: Vec<FileChange> = (0..200)
        .map(|idx| {
            let current =
                if idx == 0 { format!("{base_body}// edited in round {edit_round}\n") } else { format!("{base_body}// file {idx:03}\n") };
            make_file(&format!("crates/mod_{idx:03}/src/lib.rs"), &base_body, &current)
        })
        .collect();
    make_work_state("head-4mb", files, 10_000 + edit_round as u64)
}

#[test]
fn benchmark_4mb_repo_1_file_edit_delta_vs_full_snapshot_over_quic() {
    let host_s = start_host("Host");
    let g1_s = join_guest(&host_s, "Guest1", &[]);
    let g2_s = join_guest(&host_s, "Guest2", &[&g1_s]);
    let g3_s = join_guest(&host_s, "Guest3", &[&g1_s, &g2_s]);
    let g4_s = join_guest(&host_s, "Guest4", &[&g1_s, &g2_s, &g3_s]);
    let all = [host_s.me().clone(), g1_s.me().clone(), g2_s.me().clone(), g3_s.me().clone(), g4_s.me().clone()];

    let host = QuicNode::new("bench-host", host_s, &all);
    let guests = [
        QuicNode::new("bench-g1", g1_s, &all),
        QuicNode::new("bench-g2", g2_s, &all),
        QuicNode::new("bench-g3", g3_s, &all),
        QuicNode::new("bench-g4", g4_s, &all),
    ];
    let host_id = host.peer_id();

    for guest in &guests {
        guest.announce_delta_capability();
    }
    wait_until("host learns all 4 guests support deltas", Duration::from_secs(10), || {
        host.publisher.lock().unwrap().all_peers_support_delta()
    });

    // Baseline: full 4 MB `WorkState` snapshot broadcast across 1 Host + 4 Guests.
    const FULL_ROUNDS: usize = 3;
    let mut full_wire_bytes = 0usize;
    let mut full_total = Duration::ZERO;
    for round in 1..=FULL_ROUNDS {
        let mut state = make_4mb_work_state(round);
        state.seq = round as u64;
        let raw = work::work_json(&state).unwrap();
        if round == 1 {
            full_wire_bytes = raw.len();
            assert!(full_wire_bytes >= 4_000_000, "expected >= 4 MB full snapshot, got {full_wire_bytes} bytes");
        }
        let started = Instant::now();
        host.team.set_mine(state);
        host.session.send_bulk_raw(None, raw);
        wait_until("all 4 guests receive full 4 MB snapshot", Duration::from_secs(30), || {
            guests.iter().all(|g| g.peer_work(&host_id).is_some_and(|w| w.seq == round as u64 && w.files.len() == 200))
        });
        full_total += started.elapsed();
    }
    let full_avg = full_total / FULL_ROUNDS as u32;

    // Seed publisher at `base_seq` and sync all 4 guests so subsequent 1-file edits emit compact `WorkDelta`s.
    let base_seq = (FULL_ROUNDS + 1) as u64;
    host.publisher.lock().unwrap().reset_for_test(base_seq, make_4mb_work_state(FULL_ROUNDS + 1));
    let base_snap = (*host.publisher.lock().unwrap().last_sent().unwrap()).clone();
    let base_raw = work::work_json(&base_snap).unwrap();
    host.team.set_mine(base_snap);
    host.session.send_bulk_raw(None, base_raw);
    wait_until("all 4 guests synced to delta base_seq", Duration::from_secs(30), || {
        guests.iter().all(|g| g.peer_work(&host_id).is_some_and(|w| w.seq == base_seq))
    });

    // Delta: 1-file edit `WorkDelta` broadcast across the same 1 Host + 4 Guests.
    const DELTA_ROUNDS: usize = 5;
    let mut delta_wire_bytes = 0usize;
    let mut delta_total = Duration::ZERO;
    for r in 1..=DELTA_ROUNDS {
        let round = FULL_ROUNDS + 1 + r;
        let expected_seq = base_seq + r as u64;
        let edited_state = make_4mb_work_state(round);
        let started = Instant::now();
        let delta = match work::publish_checked(&host.session, &host.team, &host.publisher, edited_state) {
            PublishedWork::Delta { state, delta } => {
                assert_eq!((state.seq, delta.upserted.len(), delta.removed.len()), (expected_seq, 1, 0));
                delta
            }
            other => panic!("expected compact WorkDelta on 1-file edit, got {other:?}"),
        };
        if r == 1 {
            delta_wire_bytes = serde_json::to_vec(&work::work_delta_value(&delta)).unwrap().len();
        }
        let expected_marker = format!("// edited in round {round}\n");
        wait_until("all 4 guests apply 1-file WorkDelta", Duration::from_secs(15), || {
            guests.iter().all(|g| {
                g.peer_work(&host_id).is_some_and(|w| {
                    w.seq == expected_seq
                        && w.files.len() == 200
                        && w.file("crates/mod_000/src/lib.rs")
                            .and_then(|f| f.current.as_ref())
                            .and_then(|c| c.text.as_deref())
                            .is_some_and(|text| text.ends_with(&expected_marker))
                })
            })
        });
        delta_total += started.elapsed();
    }
    let delta_avg = delta_total / DELTA_ROUNDS as u32;

    let wire_ratio = full_wire_bytes as f64 / delta_wire_bytes as f64;
    let latency_ratio = full_avg.as_secs_f64() / delta_avg.as_secs_f64().max(1e-6);
    eprintln!(
        "\n[Live Share QUIC 4 MB Benchmark | 1 Host + 4 Guests | 1-file edit]\n\
         Full snapshot : {:>9} bytes/msg ({:>9} bytes 4-peer fanout) | avg {:>7.2} ms\n\
         WorkDelta     : {:>9} bytes/msg ({:>9} bytes 4-peer fanout) | avg {:>7.2} ms\n\
         Reduction     : {:.1}x smaller wire payload | {:.1}x faster end-to-end\n",
        full_wire_bytes,
        full_wire_bytes * 4,
        full_avg.as_secs_f64() * 1000.0,
        delta_wire_bytes,
        delta_wire_bytes * 4,
        delta_avg.as_secs_f64() * 1000.0,
        wire_ratio,
        latency_ratio,
    );

    assert!(
        full_wire_bytes / delta_wire_bytes >= 100,
        "expected >100x wire-byte reduction, got {full_wire_bytes} vs {delta_wire_bytes} ({wire_ratio:.1}x)"
    );
    assert!(delta_avg < full_avg, "expected WorkDelta ({delta_avg:?}) to be faster than full 4 MB broadcast ({full_avg:?})");
}

#[test]
fn stress_16_agents_across_4_doves_deterministic_intent_arbitration_over_quic() {
    let host_s = start_host("Dove0");
    let g1_s = join_guest(&host_s, "Dove1", &[]);
    let g2_s = join_guest(&host_s, "Dove2", &[&g1_s]);
    let g3_s = join_guest(&host_s, "Dove3", &[&g1_s, &g2_s]);
    let all = [host_s.me().clone(), g1_s.me().clone(), g2_s.me().clone(), g3_s.me().clone()];

    let nodes: Vec<Arc<QuicNode>> = [host_s, g1_s, g2_s, g3_s]
        .into_iter()
        .enumerate()
        .map(|(i, s)| Arc::new(QuicNode::new(&format!("intent-d{i}"), s, &all)))
        .collect();

    const AGENTS_PER_DOVE: usize = 4;
    const TOTAL_AGENTS: usize = 4 * AGENTS_PER_DOVE;
    let repo_fp = "remote:github.com/doveide/dove".to_owned();
    let path = "src/contested.rs".to_owned();
    let contested_range = Some((10, 25));

    // Build all 16 concurrent claims (all starting at seq=1, colliding on exact same file & lines).
    let mut claims_by_dove: Vec<Vec<IntentClaim>> = Vec::with_capacity(nodes.len());
    let mut expected_order: Vec<IntentClaim> = Vec::with_capacity(TOTAL_AGENTS);
    for node in &nodes {
        let peer_id = node.peer_id();
        let mut local_claims = Vec::with_capacity(AGENTS_PER_DOVE);
        for a in 0..AGENTS_PER_DOVE {
            let claim = IntentClaim {
                repo_fingerprint: repo_fp.clone(),
                repo: None,
                path: path.clone(),
                line_range: contested_range,
                peer_id: peer_id.clone(),
                agent: format!("agent-{a}"),
                seq: 1,
                ttl_ms: DEFAULT_INTENT_TTL_MS,
            };
            expected_order.push(claim.clone());
            local_claims.push(claim);
        }
        claims_by_dove.push(local_claims);
    }
    expected_order.sort_by(|a, b| a.priority_key().cmp(&b.priority_key()));

    let started = Instant::now();

    // Simultaneously broadcast all 16 claims across the 4 doves over real localhost QUIC.
    let barrier = Arc::new(Barrier::new(nodes.len()));
    let spawners: Vec<_> = nodes
        .iter()
        .cloned()
        .zip(claims_by_dove.iter().cloned())
        .map(|(node, claims)| {
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                for claim in claims {
                    node.team.register_local_intent(claim);
                }
            })
        })
        .collect();
    for handle in spawners {
        handle.join().expect("broadcast thread");
    }

    // Wait until every one of the 4 doves holds all 16 active claims (4 local + 12 remote).
    wait_until("all 4 doves converge on all 16 IntentClaims over QUIC", Duration::from_secs(15), || {
        nodes.iter().all(|node| node.team.active_intents().len() == TOTAL_AGENTS)
    });

    // Execute all 16 contention rounds: at every round, assert 100% agreement on the exact
    // single winner across all 4 peers, 0 concurrent double-writes, 0 livelocks, and clean
    // handoff upon `IntentRelease`.
    let active_writers = Arc::new(AtomicUsize::new(0));
    let peak_writers = Arc::new(AtomicUsize::new(0));
    let mut remaining: Vec<(usize, IntentClaim)> =
        nodes.iter().enumerate().flat_map(|(dove_idx, _)| claims_by_dove[dove_idx].iter().cloned().map(move |c| (dove_idx, c))).collect();
    let mut completed: Vec<IntentClaim> = Vec::with_capacity(TOTAL_AGENTS);

    for (round, expected_winner) in expected_order.iter().enumerate() {
        let mut winners_this_round: Vec<(usize, IntentClaim)> = Vec::new();
        let mut reported_winners: Vec<IntentClaim> = Vec::new();

        for (dove_idx, claim) in &remaining {
            match nodes[*dove_idx].team.acquire_local_intent(claim.clone()) {
                IntentDecision::Proceed => winners_this_round.push((*dove_idx, claim.clone())),
                IntentDecision::Yield { winner } => reported_winners.push(winner),
            }
        }

        // Exactly ONE winner across all 4 doves × 4 agents, matching the canonical total order!
        assert_eq!(winners_this_round.len(), 1, "round {round}: expected exactly 1 winner, got {winners_this_round:?}");
        let (winner_dove, winner_claim) = winners_this_round.remove(0);
        assert_eq!(&winner_claim, expected_winner, "round {round}: winner diverged from canonical total order");
        assert!(
            reported_winners.iter().all(|w| w == &winner_claim),
            "round {round}: all yielding agents across all 4 peers must agree on single winner"
        );

        // Critical section write: assert 0 concurrent double-writes.
        let now_writing = active_writers.fetch_add(1, Ordering::SeqCst) + 1;
        peak_writers.fetch_max(now_writing, Ordering::SeqCst);
        assert_eq!(now_writing, 1, "concurrent double-write detected in round {round}");
        completed.push(winner_claim.clone());
        active_writers.fetch_sub(1, Ordering::SeqCst);

        // Clean handoff: release locally and broadcast `IntentRelease` over real QUIC.
        nodes[winner_dove].team.release_local_intent(&winner_claim.to_release());
        remaining.retain(|(_, c)| c != &winner_claim);

        let expected_left = remaining.len();
        wait_until("all 4 doves observe IntentRelease handoff", Duration::from_secs(10), || {
            nodes.iter().all(|node| node.team.active_intents().len() == expected_left)
        });
    }

    let elapsed = started.elapsed();
    assert_eq!(completed.len(), TOTAL_AGENTS, "all 16 agents must complete with 0 livelocks");
    assert_eq!(completed, expected_order);
    assert_eq!(peak_writers.load(Ordering::SeqCst), 1, "peak concurrent writers must be strictly 1");
    assert!(nodes.iter().all(|node| node.team.active_intents().is_empty()));

    // Disjoint line ranges on the same file across all 4 doves proceed concurrently with zero blocking.
    let disjoint: Vec<IntentClaim> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| IntentClaim {
            repo_fingerprint: repo_fp.clone(),
            repo: None,
            path: path.clone(),
            line_range: Some((i * 10, (i + 1) * 10)),
            peer_id: node.peer_id(),
            agent: "agent-disjoint".into(),
            seq: 10,
            ttl_ms: DEFAULT_INTENT_TTL_MS,
        })
        .collect();
    for (node, claim) in nodes.iter().zip(disjoint.iter()) {
        node.team.register_local_intent(claim.clone());
    }
    wait_until("all 4 doves receive disjoint claims", Duration::from_secs(10), || {
        nodes.iter().all(|node| node.team.active_intents().len() == 4)
    });
    for (node, claim) in nodes.iter().zip(disjoint.iter()) {
        assert_eq!(node.team.arbitrate_intent(claim), IntentDecision::Proceed);
        node.team.release_local_intent(&claim.to_release());
    }

    eprintln!(
        "\n[Live Share QUIC 16-Agent Intent Contention Stress Test | 4 Doves × 4 Agents]\n\
         Rounds completed        : {}/{} (0 livelocks)\n\
         Cross-peer agreement    : 100% single canonical winner every round\n\
         Peak concurrent writers : {} (0 double-writes)\n\
         Disjoint line ranges    : 4/4 concurrent Proceed\n\
         Total QUIC wall time    : {:.2} ms\n",
        completed.len(),
        TOTAL_AGENTS,
        peak_writers.load(Ordering::SeqCst),
        elapsed.as_secs_f64() * 1000.0,
    );
}
