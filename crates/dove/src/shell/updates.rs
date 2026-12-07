//! Check for updates: asks dove's repository which releases are tagged
//! (through git, which dove needs anyway) and says whether a newer one than
//! this build is out. It only checks, it installs nothing. The last
//! check's result is remembered ([`Updates`]) for the gear popover's row
//! ("0.1.4 · up to date") and Settings › About.

use std::time::SystemTime;

use gpui_kit::*;

use crate::panes::flow::run::output;

/// Where dove's releases are tagged and published.
const REPOSITORY: &str = "https://github.com/doveide/dove.git";
pub const RELEASES: &str = "https://github.com/doveide/dove/releases";

/// This build's version ("0.1.4").
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A version as three numbers, from "v0.1.4" or "0.1.4"; pre-releases
/// ("0.2.0-rc1") are not offered.
fn parse(tag: &str) -> Option<(u64, u64, u64)> {
    let mut parts = tag.trim().trim_start_matches('v').split('.');
    let numbers = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(numbers)
}

/// The newest release tag in `git ls-remote --tags` output.
fn latest(ls_remote: &str) -> Option<(u64, u64, u64)> {
    ls_remote
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter_map(|reference| reference.strip_prefix("refs/tags/"))
        .filter_map(parse)
        .max()
}

/// What the last check found.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    /// Not checked since dove started.
    #[default]
    Unknown,
    Checking,
    UpToDate { checked: SystemTime },
    Newer { version: String, checked: SystemTime },
    Failed(String),
}

/// The remembered check: observe it (`cx.observe_global::<Updates>`) to
/// follow a check.
#[derive(Default)]
pub struct Updates {
    pub state: UpdateState,
}

impl Global for Updates {}

/// The last check's result.
pub fn state(cx: &App) -> UpdateState {
    cx.try_global::<Updates>().map(|updates| updates.state.clone()).unwrap_or_default()
}

/// What `git ls-remote` output says, against this build's `current`.
fn found(current: &str, ls_remote: &str, checked: SystemTime) -> UpdateState {
    match (parse(current), latest(ls_remote)) {
        (Some(current), Some(newest)) if newest > current => {
            UpdateState::Newer { version: format!("{}.{}.{}", newest.0, newest.1, newest.2), checked }
        }
        (Some(_), Some(_)) => UpdateState::UpToDate { checked },
        _ => UpdateState::Failed("Couldn't read dove's releases".to_string()),
    }
}

fn remember(state: UpdateState, cx: &mut App) {
    cx.set_global(Updates { state });
    cx.refresh_windows();
}

/// Check quietly, off the UI thread: the state says "checking…", then what
/// was found.
pub fn check_now(cx: &mut App) {
    if state(cx) == UpdateState::Checking {
        return;
    }
    remember(UpdateState::Checking, cx);
    let work = cx.background_executor().spawn(async move { output("git", &["ls-remote", "--tags", "--refs", REPOSITORY], None) });
    cx.spawn(async move |cx| {
        let state = match work.await {
            Ok(out) => found(VERSION, &out, SystemTime::now()),
            Err(err) => UpdateState::Failed(format!("Couldn't check for updates: {err}")),
        };
        cx.update(|cx| remember(state, cx));
    })
    .detach();
}

/// The state in a few words, after this build's version: "0.1.4 · up to
/// date", "Dove 0.1.6 is out".
pub fn summary(cx: &App) -> String {
    summary_of(&state(cx))
}

fn summary_of(state: &UpdateState) -> String {
    match state {
        UpdateState::Unknown => VERSION.to_string(),
        UpdateState::Checking => format!("{VERSION} · checking…"),
        UpdateState::UpToDate { .. } => format!("{VERSION} · up to date"),
        UpdateState::Newer { version, .. } => format!("Dove {version} is out"),
        UpdateState::Failed(_) => format!("{VERSION} · couldn't check"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    const OUT: &str = "aaa\trefs/tags/v0.1.0\nbbb\trefs/tags/v0.1.10\nccc\trefs/tags/v0.1.4\nddd\trefs/tags/v0.2.0-rc1\n";

    #[test]
    fn the_newest_release_is_compared_by_number_not_text() {
        assert_eq!(latest(OUT), Some((0, 1, 10)));
        assert_eq!(latest(""), None);
    }

    #[test]
    fn the_remembered_check_says_what_it_found() {
        let now = SystemTime::now();
        assert_eq!(found("0.1.4", OUT, now), UpdateState::Newer { version: "0.1.10".to_string(), checked: now });
        assert_eq!(found("0.1.10", OUT, now), UpdateState::UpToDate { checked: now });
        assert!(matches!(found("0.1.4", "", now), UpdateState::Failed(_)));
        assert_eq!(summary_of(&UpdateState::UpToDate { checked: now }), format!("{VERSION} · up to date"));
        assert_eq!(summary_of(&UpdateState::Newer { version: "0.1.10".into(), checked: now }), "Dove 0.1.10 is out");
    }
}
