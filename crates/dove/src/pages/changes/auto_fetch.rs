//! Settings › Git and GitHub › Check GitHub for new commits: every open
//! project with a remote is fetched once its last fetch is older than the
//! setting's minutes (`git.fetch_minutes`, 0 = never), so what waits on the
//! remote shows (the Changes view's incoming commits, the branch's ↓) without
//! pressing Fetch. A fetch that fails (offline, signed out) waits the same
//! minutes before the next try. Each project's fetch runs on its own: one
//! that stalls holds up no other, and is stopped at git's time limit.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use gpui_kit::*;

/// How often the projects are looked at.
const TICK: Duration = Duration::from_secs(30);

/// Whether a project last fetched (or tried to) at `last` is due again at
/// `now`, every `minutes`.
pub fn is_due(minutes: u64, last: Option<SystemTime>, now: SystemTime) -> bool {
    if minutes == 0 {
        return false;
    }
    match last {
        None => true,
        Some(last) => now.duration_since(last).is_ok_and(|since| since >= Duration::from_secs(minutes * 60)),
    }
}

/// Look at `projects` (each with its minutes) at `now`: fetch those due.
/// `known` is when each was last seen fetched or tried: one not due by it
/// is passed over without asking git. Returns what is known now, by
/// project: when it last fetched, or `now` for one fetched or tried (a
/// project without a remote waits its minutes, as a failed fetch does).
fn look_at(
    projects: Vec<(PathBuf, u64)>,
    known: &HashMap<PathBuf, SystemTime>,
    now: SystemTime,
    last_fetch: impl Fn(&std::path::Path) -> Option<SystemTime>,
    has_remote: impl Fn(&std::path::Path) -> bool,
    fetch: impl Fn(&std::path::Path),
) -> Vec<(PathBuf, SystemTime)> {
    let mut seen = Vec::new();
    for (root, minutes) in projects {
        if !is_due(minutes, known.get(&root).copied(), now) {
            continue;
        }
        let last = last_fetch(&root);
        if !is_due(minutes, last, now) {
            seen.extend(last.map(|last| (root, last)));
            continue;
        }
        if has_remote(&root) {
            fetch(&root);
        }
        seen.push((root, now));
    }
    seen
}

/// Start looking, for as long as dove runs. Call once at startup.
pub fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut tried: HashMap<PathBuf, SystemTime> = HashMap::new();
        // The projects being fetched now: not fetched again meanwhile.
        let fetching: Arc<Mutex<HashSet<PathBuf>>> = Arc::default();
        loop {
            cx.background_executor().timer(TICK).await;
            let projects: Vec<(PathBuf, u64)> = cx.update(|cx| {
                crate::projects::open_roots(cx)
                    .into_iter()
                    .map(|root| {
                        let minutes = crate::pages::settings::git::fetch_minutes(&root);
                        (root, minutes)
                    })
                    .filter(|(_, minutes)| *minutes > 0)
                    .collect()
            });
            if projects.is_empty() {
                continue;
            }
            let known = tried.clone();
            let fetching = fetching.clone();
            let seen: Vec<(PathBuf, SystemTime)> = cx
                .background_executor()
                .spawn(async move {
                    look_at(
                        projects,
                        &known,
                        SystemTime::now(),
                        |root| dove_git::sync::last_fetch(root).map(|fetch| fetch.at),
                        |root| dove_git::sync::remotes(root).is_ok_and(|remotes| !remotes.is_empty()),
                        |root| {
                            if !fetching.lock().unwrap_or_else(PoisonError::into_inner).insert(root.to_path_buf()) {
                                return;
                            }
                            let (root, fetching) = (root.to_path_buf(), fetching.clone());
                            std::thread::spawn(move || {
                                let _ = dove_git::stack::fetch(&root);
                                fetching.lock().unwrap_or_else(PoisonError::into_inner).remove(&root);
                            });
                        },
                    )
                })
                .await;
            tried.extend(seen);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_project_is_fetched_once_its_minutes_are_up() {
        let now = SystemTime::now();
        let ago = |minutes: u64| Some(now - Duration::from_secs(minutes * 60));
        assert!(is_due(5, None, now), "never fetched");
        assert!(!is_due(5, ago(4), now));
        assert!(is_due(5, ago(5), now));
        assert!(is_due(1, ago(30), now));
        assert!(!is_due(0, None, now), "never: not even the first time");
        assert!(!is_due(15, Some(now + Duration::from_secs(60)), now), "a clock that went back waits");
    }

    #[test]
    fn a_project_without_a_remote_is_asked_again_only_once_its_minutes_are_up() {
        let asked = std::cell::Cell::new(0);
        let fetched = std::cell::Cell::new(0);
        let root = PathBuf::from("/no-remote");
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut known = HashMap::new();
        // Ten minutes of ticks, fetching every 5 minutes.
        for tick in 0..20 {
            let now = start + TICK * tick;
            let seen = look_at(
                vec![(root.clone(), 5)],
                &known,
                now,
                |_| {
                    asked.set(asked.get() + 1);
                    None
                },
                |_| {
                    asked.set(asked.get() + 1);
                    false
                },
                |_| fetched.set(fetched.get() + 1),
            );
            known.extend(seen);
        }
        // Two git processes at 0 and 5 minutes; it was two every tick (40).
        assert_eq!(asked.get(), 4);
        assert_eq!(fetched.get(), 0);
    }

    #[test]
    fn a_project_fetched_lately_is_not_asked_until_its_minutes_are_up() {
        let asked = std::cell::Cell::new(0);
        let fetched = std::cell::Cell::new(0);
        let root = PathBuf::from("/fetched");
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut known = HashMap::new();
        for tick in 0..20 {
            let now = start + TICK * tick;
            let seen = look_at(
                vec![(root.clone(), 5)],
                &known,
                now,
                |_| {
                    asked.set(asked.get() + 1);
                    Some(start - Duration::from_secs(60))
                },
                |_| true,
                |_| fetched.set(fetched.get() + 1),
            );
            known.extend(seen);
        }
        // Read at 0 (fetched a minute ago), at 4 minutes (due: fetched), then at 9.
        assert_eq!(fetched.get(), 2);
        assert_eq!(asked.get(), 3);
    }
}
