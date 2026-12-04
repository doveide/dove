//! System notifications where the desktop dock is not offered (macOS,
//! Linux): what the dock's toasts announce (per `Notify me when`) goes to
//! the system's notification centre while Dove's window is not the active
//! one. Clicking a notification brings Dove back on that agent.
//!
//! - [`Notices`] decides what to post from snapshots alone, without a
//!   window or the system (tested below).
//! - [`SystemNotices`] reads the store and posts what [`Notices`] returns.
//!
//! On macOS the system only delivers them to a signed app bundle:
//! `cargo run -p dove` wraps dove in one (`tools/dev/macos-run.sh`).

use std::time::Instant;

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;

use super::{
    DesktopDock,
    model::{self, AgentKey, AgentSnap},
    settings::NotifyOn,
    watch::{QUIET_START, Watch},
};
use crate::agents::{AgentSession, AgentStore};

/// One notification to post: which agent, and what it says.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub key: AgentKey,
    pub title: SharedString,
    pub body: SharedString,
}

impl Notice {
    /// The id it is posted under: one per agent, so an agent's newer
    /// notice replaces its last one, and never another agent's.
    pub fn id(&self) -> SharedString {
        format!("{}/{}", self.key.session, self.key.worker.as_deref().unwrap_or_default()).into()
    }
}

/// What changed since the last look at the agents, as notices.
pub struct Notices {
    last: Vec<AgentSnap>,
    /// Until then, what agents report is the state they were restored in.
    quiet_until: Instant,
}

impl Notices {
    /// Start from `baseline`: what already happened is no news.
    pub fn new(baseline: Vec<AgentSnap>, now: Instant) -> Self {
        Self {
            last: baseline,
            quiet_until: now + QUIET_START,
        }
    }

    /// Take `next` as the latest look and return the notices due: the
    /// events `notify` asks for, unless Dove is in front (it shows them
    /// itself) or it has only just started. Either way `next` is the new
    /// baseline, so nothing is announced late.
    pub fn update(&mut self, next: Vec<AgentSnap>, notify: NotifyOn, in_front: bool, now: Instant) -> Vec<Notice> {
        let events = model::events(&self.last, &next);
        self.last = next;
        if in_front || now < self.quiet_until {
            return Vec::new();
        }
        events
            .iter()
            .filter(|event| notify.wants(event))
            .filter_map(|event| {
                let snap = self.last.iter().find(|snap| snap.key == *event.key())?;
                let (title, body) = model::describe(event, snap);
                Some(Notice {
                    key: event.key().clone(),
                    title,
                    body,
                })
            })
            .collect()
    }
}

/// [`Notices`] over the agent store, posted from Dove's main window.
pub struct SystemNotices {
    watch: Watch,
    notices: Notices,
}

impl SystemNotices {
    pub fn new(store: &Entity<AgentStore>, cx: &App) -> Self {
        let mut watch = Watch::default();
        let baseline = watch.snapshot(store, cx);
        Self {
            watch,
            notices: Notices::new(baseline, Instant::now()),
        }
    }

    /// Read the agents again and post what is due. `main_active`: Dove's
    /// window is the active one. Without a window there is nothing to post
    /// from (nor to open on a click).
    pub fn refresh(
        &mut self,
        store: &Entity<AgentStore>,
        notify: NotifyOn,
        main: Option<AnyWindowHandle>,
        main_active: bool,
        cx: &mut App,
    ) {
        let snaps = self.watch.snapshot(store, cx);
        let in_front = main.is_none() || main_active;
        let due = self.notices.update(snaps, notify, in_front, Instant::now());
        let Some(main) = main else {
            return;
        };
        for notice in due {
            if let Some(session) = self.watch.session(notice.key.session).cloned() {
                post(notice, session, main, cx);
            }
        }
    }
}

/// Ids of the notifications [`post`] sends.
struct AgentNotice;

/// Post `notice` to the system's notification centre from `main`; a click
/// opens its agent.
fn post(notice: Notice, session: Entity<AgentSession>, main: AnyWindowHandle, cx: &mut App) {
    let worker = notice.key.worker.clone();
    let notification = Notification::new()
        .id1::<AgentNotice>(notice.id())
        .title(notice.title)
        .message(notice.body)
        .system()
        .on_click(move |_, _, cx| {
            // Called inside an update of Dove's window, which `open_agent`
            // updates itself.
            let (session, worker) = (session.clone(), worker.clone());
            cx.defer(move |cx| DesktopDock::open_agent(session, worker, cx));
        });
    let _ = main.update(cx, |_, window, cx| window.push_notification(notification, cx));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::desktop_dock::model::{AgentState, EditStamp};
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn agent(session: u64, worker: Option<&str>, state: AgentState) -> AgentSnap {
        AgentSnap {
            key: AgentKey {
                session,
                worker: worker.map(Arc::from),
            },
            name: "Flock".into(),
            label: format!("Flock · {}", worker.unwrap_or("lead")).into(),
            activity: "checkout takes discount codes".into(),
            detail: "".into(),
            state,
            progress: None,
            cost: None,
            elapsed: None,
            approval: None,
            edits: EditStamp::default(),
        }
    }

    /// Notices started a while ago, so the quiet start is over.
    fn started(baseline: Vec<AgentSnap>) -> (Notices, Instant) {
        let start = Instant::now();
        (Notices::new(baseline, start), start + QUIET_START)
    }

    #[test]
    fn a_finish_in_the_background_is_posted_once() {
        let (mut notices, now) = started(vec![agent(1, None, AgentState::Working)]);
        let mut done = agent(1, None, AgentState::Done);
        done.edits = EditStamp {
            count: 2,
            added: 3,
            removed: 1,
            file: None,
        };
        let due = notices.update(vec![done.clone()], NotifyOn::default(), false, now);
        assert_eq!(
            due,
            [Notice {
                key: done.key.clone(),
                title: "Flock · lead finished".into(),
                body: "+3 −1 · checkout takes discount codes".into(),
            }]
        );
        assert!(notices.update(vec![done], NotifyOn::default(), false, now).is_empty());
    }

    #[test]
    fn nothing_while_dove_is_in_front_nor_later() {
        let (mut notices, now) = started(vec![agent(1, None, AgentState::Working)]);
        let done = vec![agent(1, None, AgentState::Done)];
        assert!(notices.update(done.clone(), NotifyOn::default(), true, now).is_empty());
        // Switching away doesn't replay it.
        assert!(notices.update(done, NotifyOn::default(), false, now).is_empty());
    }

    #[test]
    fn nothing_in_the_first_seconds_after_launch() {
        let start = Instant::now();
        let working = vec![agent(1, None, AgentState::Working), agent(2, None, AgentState::Working)];
        let mut notices = Notices::new(working, start);
        let first = vec![agent(1, None, AgentState::Done), agent(2, None, AgentState::Working)];
        assert!(notices.update(first, NotifyOn::default(), false, start).is_empty());
        let second = vec![agent(1, None, AgentState::Done), agent(2, None, AgentState::Done)];
        let due = notices.update(second, NotifyOn::default(), false, start + QUIET_START);
        let sessions: Vec<_> = due.into_iter().map(|notice| notice.key.session).collect();
        assert_eq!(sessions, [2]);
    }

    #[test]
    fn the_notify_toggles_pick_what_is_posted() {
        let working = vec![agent(1, None, AgentState::Working), agent(2, None, AgentState::Working)];
        let after = vec![agent(1, None, AgentState::Done), agent(2, None, AgentState::Failed)];
        let no_done = NotifyOn {
            done: false,
            ..NotifyOn::default()
        };
        let (mut notices, now) = started(working.clone());
        let titles: Vec<_> = notices.update(after, no_done, false, now).into_iter().map(|n| n.title).collect();
        assert_eq!(titles, ["Flock · lead failed"]);

        // An edit says nothing by default, and something with every edit on.
        let mut edited = working.clone();
        edited[0].edits = EditStamp {
            count: 1,
            added: 5,
            removed: 0,
            file: Some("src/cart.rs".into()),
        };
        let (mut notices, now) = started(working.clone());
        assert!(notices.update(edited.clone(), NotifyOn::default(), false, now).is_empty());
        let every_edit = NotifyOn {
            every_edit: true,
            ..NotifyOn::default()
        };
        let (mut notices, now) = started(working);
        let due = notices.update(edited, every_edit, false, now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "edited src/cart.rs");
        assert_eq!(due[0].body, "Flock · lead · +5 −0");
    }

    #[test]
    fn each_worker_has_its_own_notification() {
        let (mut notices, now) = started(vec![
            agent(1, Some("server"), AgentState::Working),
            agent(1, Some("tests"), AgentState::Working),
        ]);
        let due = notices.update(
            vec![agent(1, Some("server"), AgentState::Done), agent(1, Some("tests"), AgentState::Done)],
            NotifyOn::default(),
            false,
            now,
        );
        let titles: Vec<_> = due.iter().map(|notice| notice.title.clone()).collect();
        assert_eq!(titles, ["Flock · server finished", "Flock · tests finished"]);
        assert_ne!(due[0].id(), due[1].id());
    }
}
