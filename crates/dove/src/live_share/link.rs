//! The bridge's way out: team payloads queued into the dove-share session.

use dove_agent::team::{bridge::Link, wire::TeamPayload};
use dove_share::{PeerId, Session};

use super::work::{work_delta_value, work_json, work_resync_value};

pub(crate) struct ShareLink(pub Session);

impl Link for ShareLink {
    /// Queues `payload` (the session's `send` doesn't block); full work
    /// snapshots go on a bulk stream pre-encoded to JSON bytes, while deltas,
    /// resyncs, intents, agents, mail, and pings go in order on the control
    /// stream.
    fn send(&self, to: Option<&str>, payload: TeamPayload) {
        let to = to.map(PeerId::from);
        match &payload {
            TeamPayload::Work(state) => {
                if let Some(bytes) = work_json(state) {
                    self.0.send_bulk_raw(to.as_ref(), bytes);
                }
            }
            TeamPayload::WorkDelta(delta) => self.0.send(to.as_ref(), work_delta_value(delta)),
            TeamPayload::WorkResync(req) => self.0.send(to.as_ref(), work_resync_value(req)),
            _ => match serde_json::to_value(&payload) {
                Ok(value) => self.0.send(to.as_ref(), value),
                Err(err) => log::warn!("live share: can't encode a payload: {err}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use dove_agent::team::{
        state::{Person, registry},
        wire::{ChangeKind, FileChange, FileText, RepoIdentity, TeamPayload, WorkState},
    };
    use dove_share::{Identity, Network, PeerId, PeerInfo, Session, ShareEvent};

    use super::*;

    fn peer_info(name: &str) -> PeerInfo {
        PeerInfo { id: PeerId::from(""), name: name.into(), version: "test".into() }
    }

    fn next(session: &Session) -> ShareEvent {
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
                panic!("{}: timed out waiting for event", session.me().name)
            },
        ))
    }

    fn join(host: &Session, name: &str, others: &[&Session]) -> Session {
        let guest = Session::join(&Identity::generate(), &host.link().expect("link"), peer_info(name), Network::Local).expect("join");
        match next(host) {
            ShareEvent::JoinRequest(who) => host.admit(&who.id, true),
            other => panic!("expected JoinRequest, got {other:?}"),
        }
        assert!(matches!(next(&guest), ShareEvent::Admitted { .. }));
        for s in std::iter::once(host).chain(others.iter().copied()) {
            assert_eq!(next(s), ShareEvent::PeerJoined(guest.me().clone()));
        }
        guest
    }

    fn work_snapshot(total_bytes: usize, seq: u64, at_ms: u64, head: &str) -> WorkState {
        let mut files = Vec::new();
        let mut remaining = total_bytes;
        let mut idx = 0usize;
        while remaining > 0 {
            let size = remaining.min(512 * 1024);
            let content = "x".repeat(size);
            files.push(FileChange {
                path: format!("src/f{idx}.rs"),
                old_path: None,
                kind: ChangeKind::Modified,
                base: None,
                current: Some(FileText::new(content.as_bytes())),
            });
            remaining -= size;
            idx += 1;
        }
        WorkState {
            repo: RepoIdentity { remotes: vec!["github.com/dove/repo".into()], root: None },
            branch: Some("main".into()),
            head: head.into(),
            default_ref: Some("origin/main".into()),
            base: None,
            ahead: 0,
            behind: 0,
            files,
            truncated: false,
            at_ms,
            seq,
            supports_delta: false,
        }
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir =
            std::env::temp_dir().join(format!("dove-live-share-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn bulk_work_state_never_clobbers_newer_snapshot() {
        let host = Session::host(&Identity::generate(), peer_info("Hana"), Network::Local).expect("host");
        let ann = join(&host, "Ann", &[]);
        let bo = join(&host, "Bo", &[&ann]);

        let ann_root = temp_root("ann");
        let bo_root = temp_root("bo");
        let ann_team = registry().open(&ann_root);
        let bo_team = registry().open(&bo_root);
        ann_team.upsert_person(Person { id: host.me().id.to_string(), name: "Hana".into(), handle: "hana".into() });
        bo_team.upsert_person(Person { id: ann.me().id.to_string(), name: "Ann".into(), handle: "ann".into() });

        let host_link = ShareLink(host.clone());
        let ann_link = ShareLink(ann.clone());

        let run_rounds =
            |label: &str, sender: &ShareLink, sender_id: &str, to: &str, receiver: &Session, team: &dove_agent::team::state::Team| {
                for r in 0..5u64 {
                    let seq_old = r * 2 + 1;
                    let seq_new = r * 2 + 2;
                    let v1 = work_snapshot(2 * 1024 * 1024, seq_old, seq_old * 1000, "v1-stale");
                    let v2 = work_snapshot(0, seq_new, seq_new * 1000, "v2-fresh");

                    sender.send(Some(to), TeamPayload::Work(v1));
                    sender.send(Some(to), TeamPayload::Work(v2));

                    let mut seen = 0;
                    let deadline = Instant::now() + Duration::from_secs(20);
                    while seen < 2 && Instant::now() < deadline {
                        if let ShareEvent::Payload { from, payload } = next(receiver)
                            && from.as_str() == sender_id
                            && let Ok(TeamPayload::Work(work)) = serde_json::from_value::<TeamPayload>(payload)
                        {
                            team.set_work(from.as_str(), work);
                            seen += 1;
                        }
                    }
                    assert_eq!(seen, 2, "{label} round {r}: expected both bulk work states");
                    let final_work =
                        team.teammates().into_iter().find(|tm| tm.person.id == sender_id).and_then(|tm| tm.work).expect("final work");
                    assert_eq!(final_work.seq, seq_new, "{label} round {r}: stale WorkState clobbered newer snapshot");
                    assert_eq!(final_work.head, "v2-fresh", "{label} round {r}: stale head");
                }
            };

        run_rounds("host->guest", &host_link, host.me().id.as_str(), ann.me().id.as_str(), &ann, &ann_team);
        run_rounds("guest->guest", &ann_link, ann.me().id.as_str(), bo.me().id.as_str(), &bo, &bo_team);

        // Also verify unsequenced (`seq == 0`) bulk snapshots ordered by `at_ms`.
        let legacy_old = work_snapshot(2 * 1024 * 1024, 0, 50_000, "legacy-stale");
        let legacy_new = work_snapshot(0, 0, 60_000, "legacy-fresh");
        host_link.send(Some(ann.me().id.as_str()), TeamPayload::Work(legacy_old));
        host_link.send(Some(ann.me().id.as_str()), TeamPayload::Work(legacy_new));
        let mut legacy_seen = 0;
        let deadline = Instant::now() + Duration::from_secs(20);
        while legacy_seen < 2 && Instant::now() < deadline {
            if let ShareEvent::Payload { from, payload } = next(&ann)
                && from == host.me().id
                && let Ok(TeamPayload::Work(work)) = serde_json::from_value::<TeamPayload>(payload)
            {
                ann_team.set_work(from.as_str(), work);
                legacy_seen += 1;
            }
        }
        assert_eq!(legacy_seen, 2);
        let final_legacy = ann_team
            .teammates()
            .into_iter()
            .find(|tm| tm.person.id == host.me().id.as_str())
            .and_then(|tm| tm.work)
            .expect("legacy final work");
        assert_eq!(final_legacy.at_ms, 60_000);
        assert_eq!(final_legacy.head, "legacy-fresh");

        host.end();
        registry().close(&ann_root);
        registry().close(&bo_root);
        let _ = std::fs::remove_dir_all(&ann_root);
        let _ = std::fs::remove_dir_all(&bo_root);
    }

    #[test]
    fn four_dove_bulk_work_state_burst_never_ends_stale() {
        let host = Session::host(&Identity::generate(), peer_info("D0"), Network::Local).expect("host");
        let d1 = join(&host, "D1", &[]);
        let d2 = join(&host, "D2", &[&d1]);
        let d3 = join(&host, "D3", &[&d1, &d2]);
        let sessions = [host, d1, d2, d3];

        let mut roots = Vec::new();
        let mut teams = Vec::new();
        for (i, _) in sessions.iter().enumerate() {
            let root = temp_root(&format!("burst-{i}"));
            let team = registry().open(&root);
            for (j, other) in sessions.iter().enumerate() {
                if i != j {
                    team.upsert_person(Person { id: other.me().id.to_string(), name: other.me().name.clone(), handle: format!("d{j}") });
                }
            }
            roots.push(root);
            teams.push(team);
        }

        const UPDATES_PER_DOVE: u64 = 10;
        const EXPECTED_PER_VIEWER: usize = 3 * UPDATES_PER_DOVE as usize;

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(sessions.len()));
        let mut senders = Vec::new();
        for (d, session) in sessions.iter().enumerate() {
            let barrier = barrier.clone();
            let link = ShareLink(session.clone());
            senders.push(std::thread::spawn(move || {
                barrier.wait();
                for k in 1..=UPDATES_PER_DOVE {
                    let size = if k % 2 == 1 { 400 * 1024 } else { 2 * 1024 };
                    let at_ms = (d as u64 + 1) * 100_000 + k * 1000;
                    let ws = work_snapshot(size, k, at_ms, &format!("d{d}-k{k}"));
                    link.send(None, TeamPayload::Work(ws));
                }
            }));
        }

        let mut receivers = Vec::new();
        for (i, session) in sessions.iter().enumerate() {
            let session = session.clone();
            let team = teams[i].clone();
            receivers.push(std::thread::spawn(move || {
                let mut seen = 0usize;
                let deadline = Instant::now() + Duration::from_secs(20);
                while seen < EXPECTED_PER_VIEWER && Instant::now() < deadline {
                    if let ShareEvent::Payload { from, payload } = next(&session)
                        && let Ok(TeamPayload::Work(work)) = serde_json::from_value::<TeamPayload>(payload)
                    {
                        team.set_work(from.as_str(), work);
                        seen += 1;
                    }
                }
                seen
            }));
        }

        for h in senders {
            h.join().expect("sender thread");
        }
        for (i, h) in receivers.into_iter().enumerate() {
            assert_eq!(h.join().expect("receiver thread"), EXPECTED_PER_VIEWER, "dove {i} missed bulk work updates");
        }

        for (viewer, team) in teams.iter().enumerate() {
            for (sender, session) in sessions.iter().enumerate() {
                if viewer == sender {
                    continue;
                }
                let final_work = team
                    .teammates()
                    .into_iter()
                    .find(|tm| tm.person.id == session.me().id.as_str())
                    .and_then(|tm| tm.work)
                    .expect("final work");
                assert_eq!(final_work.seq, UPDATES_PER_DOVE, "pair {viewer}<-{sender} ended on stale seq {}", final_work.seq);
                assert_eq!(final_work.head, format!("d{sender}-k{UPDATES_PER_DOVE}"));
            }
        }

        sessions[0].end();
        for root in roots {
            registry().close(&root);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
