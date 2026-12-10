//! A payload from a teammate's dove, as dove reads it out of a Live Share
//! frame (dove-agent, `team/wire.rs`), and their work fed to the team the
//! way dove does (`team/state.rs`): conflicts against this dove's work and
//! against a planned edit.
#![no_main]

use std::sync::LazyLock;

use dove_agent::team::{
    state::{Person, Team, registry},
    wire::{FileChange, TeamPayload, WorkState, normalize_remote},
};
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

const PEER: &str = "peer";

static TEAM: LazyLock<std::sync::Arc<Team>> = LazyLock::new(|| {
    let team = registry().open(&std::env::temp_dir());
    team.upsert_person(Person { id: PEER.into(), name: "Peer".into(), handle: "peer".into() });
    team
});

fuzz_target!(|data: &[u8]| {
    // A frame's payload is JSON already parsed; dove reads the payload from it.
    let Ok(value) = serde_json::from_slice::<Value>(data) else { return };
    let Ok(payload) = serde_json::from_value::<TeamPayload>(value) else { return };
    let again: TeamPayload = serde_json::from_value(serde_json::to_value(&payload).unwrap()).expect("a payload that was read reads back");
    assert_eq!(again, payload);
    let TeamPayload::Work(theirs) = payload else { return };

    for remote in &theirs.repo.remotes {
        normalize_remote(remote);
    }
    // My work: every file they changed, changed back from theirs to their
    // base, so each file is changed on both sides.
    let mine = WorkState {
        files: theirs
            .files
            .iter()
            .map(|file| FileChange { base: file.current.clone(), current: file.base.clone(), ..file.clone() })
            .collect(),
        ..theirs.clone()
    };
    let team = &*TEAM;
    team.set_mine(mine);
    team.set_work(PEER, theirs.clone());
    team.conflicts();
    for file in &theirs.files {
        let base = file.base.as_ref().and_then(|base| base.text.as_deref());
        let current = file.current.as_ref().and_then(|current| current.text.as_deref());
        team.overlaps(&file.path, base, current);
        team.overlaps(&file.path, current, None);
        if let Some(old) = &file.old_path {
            team.overlaps(old, current, base);
        }
    }
});
