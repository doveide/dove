//! Settings › Git and GitHub › Check GitHub for new commits: every open
//! project with a remote is fetched once its last fetch is older than the
//! setting's minutes (`git.fetch_minutes`, 0 = never), so what waits on the
//! remote shows (the Changes view's incoming commits, the branch's ↓) without
//! pressing Fetch. A fetch that fails (offline, signed out) waits the same
//! minutes before the next try.

use std::{
    collections::HashMap,
    path::PathBuf,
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

/// Start looking, for as long as dove runs. Call once at startup.
pub fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut tried: HashMap<PathBuf, SystemTime> = HashMap::new();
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
            let attempts = tried.clone();
            let fetched: Vec<PathBuf> = cx
                .background_executor()
                .spawn(async move {
                    let now = SystemTime::now();
                    let mut fetched = Vec::new();
                    for (root, minutes) in projects {
                        let last = dove_git::sync::last_fetch(&root).map(|fetch| fetch.at).into_iter().chain(attempts.get(&root).copied()).max();
                        if !is_due(minutes, last, now) || !dove_git::sync::remotes(&root).is_ok_and(|remotes| !remotes.is_empty()) {
                            continue;
                        }
                        let _ = dove_git::stack::fetch(&root);
                        fetched.push(root);
                    }
                    fetched
                })
                .await;
            let now = SystemTime::now();
            for root in fetched {
                tried.insert(root, now);
            }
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
}
