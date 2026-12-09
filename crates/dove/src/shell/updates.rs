//! Check for updates: asks GitHub for dove's latest published release (a
//! tag pushed before its release is out doesn't count) and says whether
//! it is newer than this build. It only checks, it installs nothing. The
//! last check's result is remembered ([`Updates`]) for the gear popover's
//! row ("0.1.4 · up to date") and Settings › About.

use std::time::SystemTime;

use gpui_kit::*;

use crate::pages::flows::add::{fetch_text, github_api};

/// Where dove's releases are published, on GitHub.
const REPOSITORY: &str = "doveide/dove";
pub const RELEASES: &str = "https://github.com/doveide/dove/releases";

/// This build's version ("0.1.4").
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A version as three numbers and whether it is a release, from "v0.1.4"
/// or "0.1.4": a pre-release ("0.2.0-beta.1") comes before the release of
/// its numbers.
fn parse(tag: &str) -> Option<((u64, u64, u64), bool)> {
    let tag = tag.trim().trim_start_matches('v');
    let (numbers, release) = match tag.split_once('-') {
        Some((numbers, _)) => (numbers, false),
        None => (tag.split('+').next()?, true),
    };
    let mut parts = numbers.split('.');
    let numbers = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some((numbers, release))
}

/// The version of the release in GitHub's `releases/latest` answer.
fn latest(release: &str) -> Option<String> {
    let release: serde_json::Value = serde_json::from_str(release).ok()?;
    let tag = release.get("tag_name")?.as_str()?;
    Some(tag.trim().trim_start_matches('v').to_owned())
}

/// What the last check found.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    /// Not checked since dove started.
    #[default]
    Unknown,
    Checking,
    UpToDate {
        checked: SystemTime,
    },
    Newer {
        version: String,
        checked: SystemTime,
    },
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

/// What GitHub's latest release says, against this build's `current`.
fn found(current: &str, release: &str, checked: SystemTime) -> UpdateState {
    let newest = latest(release);
    match (parse(current), newest.as_deref().and_then(parse)) {
        (Some(current), Some(newest_version)) if newest_version > current => {
            UpdateState::Newer { version: newest.unwrap_or_default(), checked }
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
    let url = format!("{}/repos/{REPOSITORY}/releases/latest", github_api());
    // Gives up after `fetch_text`'s timeout, so "checking…" always ends.
    let work = cx.background_executor().spawn(async move { fetch_text(&url) });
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

    const RELEASE: &str = r#"{"tag_name":"v0.1.10","name":"dove 0.1.10","draft":false,"prerelease":false}"#;

    #[test]
    fn the_newest_release_is_compared_by_number_not_text() {
        assert_eq!(latest(RELEASE).as_deref(), Some("0.1.10"));
        assert_eq!(latest(""), None);
        assert!(parse("0.1.10") > parse("0.1.4"));
    }

    #[test]
    fn the_remembered_check_says_what_it_found() {
        let now = SystemTime::now();
        assert_eq!(found("0.1.4", RELEASE, now), UpdateState::Newer { version: "0.1.10".to_string(), checked: now });
        assert_eq!(found("0.1.10", RELEASE, now), UpdateState::UpToDate { checked: now });
        assert!(matches!(found("0.1.4", "", now), UpdateState::Failed(_)));
        assert_eq!(summary_of(&UpdateState::UpToDate { checked: now }), format!("{VERSION} · up to date"));
        assert_eq!(summary_of(&UpdateState::Newer { version: "0.1.10".into(), checked: now }), "Dove 0.1.10 is out");
    }

    #[test]
    fn a_pre_release_build_learns_of_its_release() {
        let now = SystemTime::now();
        let release = |tag: &str| format!(r#"{{"tag_name":"{tag}"}}"#);
        assert_eq!(found("0.2.0-beta.1", &release("v0.2.0"), now), UpdateState::Newer { version: "0.2.0".to_string(), checked: now });
        assert_eq!(found("0.2.0-beta.1", &release("v0.1.9"), now), UpdateState::UpToDate { checked: now });
        assert_eq!(found("0.2.0", &release("v0.2.0"), now), UpdateState::UpToDate { checked: now });
        assert_eq!(parse("0.2.0+abc"), Some(((0, 2, 0), true)));
    }
}
