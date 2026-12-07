//! Settings ▸ Check for updates: asks dove's repository which releases are
//! tagged (through git, which dove needs anyway) and says whether a newer
//! one than this build is out, with a link to its release page.

use gpui_kit::*;

use crate::{panes::flow::run::output, project::NoticeLevel, workspace::notify};

/// Where dove's releases are tagged and published.
const REPOSITORY: &str = "https://github.com/doveide/dove.git";
const RELEASES: &str = "https://github.com/doveide/dove/releases";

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

/// What the check found, as the notice says it.
fn verdict(current: &str, ls_remote: &str) -> (NoticeLevel, String) {
    match (parse(current), latest(ls_remote)) {
        (Some(current), Some(newest)) if newest > current => (
            NoticeLevel::Info,
            format!("Dove {}.{}.{} is out (you have {VERSION}): {RELEASES}", newest.0, newest.1, newest.2),
        ),
        (Some(_), Some(_)) => (NoticeLevel::Success, format!("Dove {VERSION} is the latest")),
        _ => (NoticeLevel::Error, "Couldn't read dove's releases".to_string()),
    }
}

/// Check, off the UI thread, and say what was found.
pub fn check(window: &mut Window, cx: &mut App) {
    notify(window, cx, NoticeLevel::Info, "Checking for updates…");
    let work = cx.background_executor().spawn(async move {
        output("git", &["ls-remote", "--tags", "--refs", REPOSITORY], None)
    });
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        let result = work.await;
        let _ = handle.update(cx, |_, window, cx| {
            let (level, text) = match result {
                Ok(out) => verdict(VERSION, &out),
                Err(err) => (NoticeLevel::Error, format!("Couldn't check for updates: {err}")),
            };
            let newer = level == NoticeLevel::Info;
            notify(window, cx, level, text);
            if newer {
                cx.open_url(RELEASES);
            }
        });
    })
    .detach();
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
        assert_eq!(verdict("0.1.4", OUT).0, NoticeLevel::Info);
        assert!(verdict("0.1.4", OUT).1.starts_with("Dove 0.1.10 is out"));
        assert_eq!(verdict("0.1.10", OUT).0, NoticeLevel::Success);
        assert_eq!(verdict("0.1.4", "").0, NoticeLevel::Error);
    }
}
