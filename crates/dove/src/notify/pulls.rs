//! Pull requests (Settings › Notifications › "A pull request gets a review
//! or comment"; frame 167831's "lena-k asked for changes on PR #44"): every
//! few minutes each open project's own pull requests are read through
//! `gh`, as the Changes tab's inbox reads them. A review that asks for
//! changes or approves, and comments by others, are told with Open PR and
//! Fix with agents. What stood when a project was first read is only
//! learned. A project `gh` can't ask about (not installed, signed out, no
//! GitHub remote) is not asked again until dove starts again.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::*;

use super::{Kind, Notice};
use crate::github::{self, GhError, Inbox, PrDetail, PrSummary, ReviewState};

/// How often the pull requests are read, and how long after dove started
/// the first time (not to slow the start).
const EVERY: Duration = Duration::from_secs(5 * 60);
const FIRST: Duration = Duration::from_secs(20);

/// What was known of one pull request at the last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub review: ReviewState,
    /// Comments by others not read yet.
    pub unread: u32,
}

impl Seen {
    fn of(pr: &PrSummary) -> Self {
        Seen { review: pr.review, unread: pr.unread }
    }
}

/// What a pull request has to tell since the last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    ChangesRequested,
    Approved,
    Comments,
}

/// What `now` tells after `before` (`None`: first seen, nothing to tell).
/// A review's verdict comes first; else new comments by others.
pub fn news(before: Option<Seen>, now: &PrSummary) -> Option<News> {
    let before = before?;
    if now.review != before.review {
        match now.review {
            ReviewState::ChangesRequested => return Some(News::ChangesRequested),
            ReviewState::Approved => return Some(News::Approved),
            _ => {}
        }
    }
    (now.unread > before.unread).then_some(News::Comments)
}

/// Who wrote the latest review comment that isn't yours.
pub fn latest_other(detail: &PrDetail) -> Option<String> {
    detail
        .threads
        .iter()
        .flat_map(|thread| &thread.comments)
        .filter(|comment| comment.author != detail.login)
        .max_by_key(|comment| comment.created)
        .map(|comment| comment.author.clone())
}

/// The notification's title.
pub fn title(news: News, number: u64, who: Option<&str>) -> String {
    match (news, who) {
        (News::ChangesRequested, Some(who)) => format!("{who} asked for changes on PR #{number}"),
        (News::ChangesRequested, None) => format!("Changes were asked for on PR #{number}"),
        (News::Approved, _) => format!("PR #{number} was approved"),
        (News::Comments, Some(who)) => format!("{who} commented on PR #{number}"),
        (News::Comments, None) => format!("New comments on PR #{number}"),
    }
}

/// Under the title: "3 comments" (unread first), else the PR's title.
pub fn detail(pr: &PrSummary) -> String {
    match if pr.unread > 0 { pr.unread } else { pr.comments } {
        0 => pr.title.clone(),
        1 => "1 comment".to_owned(),
        n => format!("{n} comments"),
    }
}

#[derive(Default)]
struct Watch {
    seen: HashMap<(PathBuf, u64), Seen>,
    /// Projects read at least once: their pull requests are known.
    read: HashSet<PathBuf>,
    /// Projects `gh` can't ask about.
    unreachable: HashSet<PathBuf>,
    _poll: Option<Task<()>>,
}

impl Global for Watch {}

/// Start reading (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Watch>() {
        return;
    }
    let poll = cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST).await;
        loop {
            let roots = cx.update(|cx| {
                let watch = cx.global::<Watch>();
                crate::projects::open_roots(cx).into_iter().filter(|root| !watch.unreachable.contains(root)).collect::<Vec<_>>()
            });
            for root in roots {
                let asked = root.clone();
                let inbox = cx.background_executor().spawn(async move { github::inbox(&asked) }).await;
                let told = cx.update(|cx| learn(&root, inbox, cx));
                for (pr, news) in told {
                    // Who asked for changes or commented: the latest review
                    // comment by someone else.
                    let asked = root.clone();
                    let number = pr.number;
                    let who = match news {
                        News::Approved => None,
                        _ => cx
                            .background_executor()
                            .spawn(async move { github::pr(&asked, number) })
                            .await
                            .ok()
                            .and_then(|detail| latest_other(&detail)),
                    };
                    cx.update(|cx| tell(&root, &pr, news, who, cx));
                }
            }
            cx.background_executor().timer(EVERY).await;
        }
    });
    cx.set_global(Watch { _poll: Some(poll), ..Watch::default() });
}

/// Take in `root`'s inbox; what is new to tell.
fn learn(root: &Path, inbox: Result<Inbox, GhError>, cx: &mut App) -> Vec<(PrSummary, News)> {
    let watch = cx.global_mut::<Watch>();
    let inbox = match inbox {
        Ok(inbox) => inbox,
        Err(GhError::Missing | GhError::SignedOut | GhError::NoRemote) => {
            watch.unreachable.insert(root.to_path_buf());
            return Vec::new();
        }
        Err(err) => {
            log::debug!("pull requests of {}: {err}", root.display());
            return Vec::new();
        }
    };
    let first = watch.read.insert(root.to_path_buf());
    let mut told = Vec::new();
    // Yours: the ones a review or a comment is about.
    for pr in inbox.mine {
        let key = (root.to_path_buf(), pr.number);
        let before = watch.seen.insert(key, Seen::of(&pr));
        if !first && let Some(news) = news(before, &pr) {
            told.push((pr, news));
        }
    }
    told
}

fn tell(root: &Path, pr: &PrSummary, news: News, who: Option<String>, cx: &mut App) {
    let number = pr.number;
    let project = crate::spending::project_name(&root.to_string_lossy());
    let open = {
        let root = root.to_path_buf();
        move |window: &mut Window, cx: &mut App| {
            crate::projects::open_project(root.clone(), window, cx);
            window.defer(cx, move |window, cx| window.dispatch_action(Box::new(github::OpenPullRequest { number, review: false }), cx));
        }
    };
    let mut notice = Notice::new(Kind::PullRequest, format!("pr:{}:{number}", root.display()), title(news, number, who.as_deref()))
        .detail(detail(pr))
        .project(project)
        .source(format!("pr:{}:{number}", root.display()), format!("PR #{number}"))
        .open(open.clone())
        .action("Open PR", open);
    if news != News::Approved {
        let root = root.to_path_buf();
        notice = notice.action("Fix with agents", move |window, cx| {
            crate::projects::open_project(root.clone(), window, cx);
            window.defer(cx, move |window, cx| window.dispatch_action(Box::new(github::AskFlock { number }), cx));
        });
    }
    super::post(notice, cx);
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use chrono::{TimeZone as _, Utc};

    use super::*;
    use crate::github::{Checks, Comment, Thread};

    fn pr(review: ReviewState, unread: u32, comments: u32) -> PrSummary {
        PrSummary {
            number: 44,
            title: "tabs remember scroll".into(),
            author: "me".into(),
            head: "feat/scroll".into(),
            base: "main".into(),
            updated: Utc.with_ymd_and_hms(2026, 3, 10, 12, 0, 0).unwrap(),
            merged: None,
            draft: false,
            review,
            checks: Checks::default(),
            comments,
            unread,
            url: String::new(),
        }
    }

    #[test]
    fn a_verdict_or_new_comments_are_news_once_the_pr_is_known() {
        let before = Seen { review: ReviewState::Required, unread: 0 };
        assert_eq!(news(None, &pr(ReviewState::ChangesRequested, 3, 3)), None, "first seen: only learned");
        assert_eq!(news(Some(before), &pr(ReviewState::ChangesRequested, 3, 3)), Some(News::ChangesRequested));
        assert_eq!(news(Some(before), &pr(ReviewState::Approved, 0, 0)), Some(News::Approved));
        assert_eq!(news(Some(before), &pr(ReviewState::Required, 2, 2)), Some(News::Comments));
        assert_eq!(news(Some(before), &pr(ReviewState::Required, 0, 4)), None, "your own comments are no news");
        let read = Seen { review: ReviewState::ChangesRequested, unread: 3 };
        assert_eq!(news(Some(read), &pr(ReviewState::ChangesRequested, 3, 3)), None, "nothing changed");
        assert_eq!(news(Some(read), &pr(ReviewState::ChangesRequested, 1, 3)), None, "read some");
    }

    #[test]
    fn the_notification_says_who_and_how_many() {
        let at = |minute| Utc.with_ymd_and_hms(2026, 3, 10, 12, minute, 0).unwrap();
        let comment = |author: &str, minute| Comment { id: String::new(), author: author.into(), body: String::new(), created: at(minute) };
        let thread = |comments| Thread {
            id: String::new(),
            path: "src/tabs.rs".into(),
            line: Some(3),
            original_line: Some(3),
            side: crate::github::Side::Right,
            resolved: false,
            outdated: false,
            comments,
        };
        let pull = PrDetail {
            id: String::new(),
            login: "me".into(),
            summary: pr(ReviewState::ChangesRequested, 3, 3),
            base_sha: String::new(),
            head_sha: String::new(),
            files: Vec::new(),
            threads: vec![thread(vec![comment("sam", 1), comment("me", 9)]), thread(vec![comment("lena-k", 5)])],
        };
        let who = latest_other(&pull);
        assert_eq!(who.as_deref(), Some("lena-k"), "your own later reply doesn't count");
        assert_eq!(title(News::ChangesRequested, 44, who.as_deref()), "lena-k asked for changes on PR #44");
        assert_eq!(title(News::Comments, 44, None), "New comments on PR #44");
        assert_eq!(detail(&pr(ReviewState::ChangesRequested, 3, 5)), "3 comments");
        assert_eq!(detail(&pr(ReviewState::Approved, 0, 1)), "1 comment");
        assert_eq!(detail(&pr(ReviewState::Approved, 0, 0)), "tabs remember scroll");
    }
}
