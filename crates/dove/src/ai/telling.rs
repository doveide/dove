//! Settings › Agents › Telling you: when a task comes to need you, or is
//! ready to review, a notice in the window's corner, a sound, both or
//! nothing, as each setting says. Every task of every project is watched
//! (a task elsewhere still needs you); what they stood at when dove started
//! announces nothing.

use std::{collections::HashMap, time::Duration};

use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;

use super::ids;
use crate::{
    agents::{AgentStore, AgentStoreEvent},
    settings::store,
    tasks::{self, Column},
};

/// How often the tasks are looked at besides each change the agent store
/// reports (a column can move without one, e.g. a review's files).
const POLL: Duration = Duration::from_secs(1);

/// What one of the settings asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tell {
    pub notice: bool,
    pub sound: bool,
}

impl Tell {
    pub fn parse(value: &str) -> Self {
        match value {
            "notice_sound" => Tell { notice: true, sound: true },
            "notice" => Tell { notice: true, sound: false },
            "sound" => Tell { notice: false, sound: true },
            _ => Tell { notice: false, sound: false },
        }
    }
}

/// What a task's move from `before` to `now` announces: needs you, or
/// ready to review (from working).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    NeedsYou,
    Ready,
}

pub fn event(before: Option<Column>, now: Column) -> Option<Event> {
    match (before, now) {
        (Some(before), Column::NeedsYou) if before != Column::NeedsYou => Some(Event::NeedsYou),
        (Some(Column::Working), Column::ReadyToReview) => Some(Event::Ready),
        _ => None,
    }
}

#[derive(Default)]
struct Watch {
    seen: HashMap<EntityId, Column>,
    /// A look is queued for the end of this update: a burst of store
    /// events makes one.
    queued: bool,
    _poll: Option<Task<()>>,
    _store: Option<Subscription>,
}

impl Global for Watch {}

/// Start watching (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Watch>() {
        return;
    }
    cx.set_global(Watch::default());
    look(cx);
    let poll = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            cx.update(look);
        }
    });
    cx.global_mut::<Watch>()._poll = Some(poll);
    // A task can need you and be answered inside one poll; the store's
    // events catch the moment it changes.
    let store = AgentStore::global(cx);
    let subscription = cx.subscribe(&store, |_, event: &AgentStoreEvent, cx| {
        if !matches!(event, AgentStoreEvent::Activity(_) | AgentStoreEvent::Changed) {
            return;
        }
        let watch = cx.global_mut::<Watch>();
        if watch.queued {
            return;
        }
        watch.queued = true;
        cx.defer(|cx| {
            cx.global_mut::<Watch>().queued = false;
            look(cx);
        });
    });
    cx.global_mut::<Watch>()._store = Some(subscription);
}

fn look(cx: &mut App) {
    let sessions = AgentStore::read_global(cx).sessions().to_vec();
    let mut now: HashMap<EntityId, Column> = HashMap::with_capacity(sessions.len());
    let mut told: Vec<(Event, SharedString)> = Vec::new();
    let first = cx.global::<Watch>().seen.is_empty();
    for session in &sessions {
        let task = tasks::summarize(session, cx);
        let before = cx.global::<Watch>().seen.get(&session.entity_id()).copied();
        // A task dove only just learned of starts its watch without a word.
        if !first && let Some(event) = event(before, task.column) {
            told.push((event, task.title.clone()));
        }
        now.insert(session.entity_id(), task.column);
    }
    cx.global_mut::<Watch>().seen = now;
    for (event, title) in told {
        let (setting, text) = match event {
            Event::NeedsYou => (ids::NOTIFY_NEEDS, format!("{title} needs you")),
            Event::Ready => (ids::NOTIFY_READY, format!("{title} is ready to review")),
        };
        let tell = Tell::parse(&store::get::<String>(setting, None));
        log::info!("telling you: {text} (notice: {}, sound: {})", tell.notice, tell.sound);
        if tell.notice {
            for handle in cx.windows() {
                let text = text.clone();
                let _ = handle.update(cx, |_, window, cx| window.push_notification(Notification::info(text).autohide(true), cx));
            }
        }
        if tell.sound {
            play_sound();
        }
    }
}

/// The system's notification sound.
fn play_sound() {
    #[cfg(windows)]
    {
        // user32's MessageBeep; the `windows` crate's binding needs a
        // feature dove doesn't otherwise build.
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(kind: u32) -> i32;
        }
        /// MB_ICONASTERISK: the system's "information" sound.
        const ASTERISK: u32 = 0x40;
        // SAFETY: MessageBeep takes a sound type and only queues the sound.
        if unsafe { MessageBeep(ASTERISK) } == 0 {
            log::warn!("playing the notice sound: {}", std::io::Error::last_os_error());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("afplay").arg("/System/Library/Sounds/Glass.aiff").spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("canberra-gtk-play").args(["-i", "message-new-instant"]).spawn();
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_task_tells_once_it_needs_you_or_is_ready_from_work() {
        assert_eq!(event(Some(Column::Working), Column::NeedsYou), Some(Event::NeedsYou));
        assert_eq!(event(Some(Column::NeedsYou), Column::NeedsYou), None, "still waiting: said already");
        assert_eq!(event(None, Column::NeedsYou), None, "just seen: nothing to say");
        assert_eq!(event(Some(Column::Working), Column::ReadyToReview), Some(Event::Ready));
        assert_eq!(event(Some(Column::Done), Column::ReadyToReview), None, "undone review: not news");
        assert_eq!(Tell::parse("notice_sound"), Tell { notice: true, sound: true });
        assert_eq!(Tell::parse("off"), Tell { notice: false, sound: false });
    }
}
