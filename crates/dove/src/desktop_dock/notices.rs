//! System notifications where the desktop dock is not offered (macOS,
//! Linux): what the dock's toasts announce (per `Notify me when`) goes to
//! the system's notification centre while Dove's window is not the active
//! one. Clicking a notification brings Dove back on that agent.
//!
//! On macOS the system only delivers them to a bundled `dove.app`; a bare
//! `cargo run` build posts nothing.

use std::time::Instant;

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;

use super::{
    DesktopDock,
    model::{self, AgentSnap},
    settings::NotifyOn,
    watch::{QUIET_START, Watch},
};
use crate::agents::AgentStore;

/// Ids of the notifications: one per agent, a newer one replacing it.
struct AgentNotice;

pub struct Notices {
    watch: Watch,
    /// Every agent, as last seen.
    all: Vec<AgentSnap>,
    created: Instant,
}

impl Notices {
    pub fn new(store: &Entity<AgentStore>, cx: &App) -> Self {
        let mut watch = Watch::default();
        // The first snapshot sets the baseline: what already happened is no news.
        let all = watch.snapshot(store, cx);
        Self {
            watch,
            all,
            created: Instant::now(),
        }
    }

    /// Read the agents again and post what changed that `notify` asks
    /// for, unless `main` (Dove's window) is the active window.
    pub fn refresh(
        &mut self,
        store: &Entity<AgentStore>,
        notify: NotifyOn,
        main: Option<AnyWindowHandle>,
        main_active: bool,
        cx: &mut App,
    ) {
        let snaps = self.watch.snapshot(store, cx);
        let events = model::events(&self.all, &snaps);
        self.all = snaps;
        // Dove's window is in front and shows it itself.
        let Some(main) = main.filter(|_| !main_active) else {
            return;
        };
        if self.created.elapsed() < QUIET_START {
            return;
        }
        for event in events.iter().filter(|event| notify.wants(event)) {
            let key = event.key();
            let (Some(snap), Some(session)) = (
                self.all.iter().find(|snap| snap.key == *key),
                self.watch.session(key.session).cloned(),
            ) else {
                continue;
            };
            let (title, detail) = model::describe(event, snap);
            let worker = key.worker.clone();
            let id = format!("{}/{}", key.session, worker.as_deref().unwrap_or_default());
            let notice = Notification::new()
                .id1::<AgentNotice>(SharedString::from(id))
                .title(title)
                .message(detail)
                .system()
                .on_click(move |_, _, cx| {
                    // Called inside an update of Dove's window, which
                    // `open_agent` updates itself.
                    let (session, worker) = (session.clone(), worker.clone());
                    cx.defer(move |cx| DesktopDock::open_agent(session, worker, cx));
                });
            let _ = main.update(cx, |_, window, cx| window.push_notification(notice, cx));
        }
    }
}
