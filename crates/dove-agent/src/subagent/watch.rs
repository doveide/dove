//! A worker's own transcript events, forwarded to the session's UI as
//! `Event::Worker` so it can be watched. Text deltas are coalesced per item
//! and flushed every [`FLUSH_EVERY`], so thirty workers streaming at once
//! send a few dozen events a second instead of thousands; any other event
//! flushes first, so the order of what a watcher sees is the worker's.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use dove_agent_model::{Event, ItemId};

/// How long text deltas wait to be merged.
pub(crate) const FLUSH_EVERY: Duration = Duration::from_millis(33);

/// Where forwarded events go: the session's UI.
pub(crate) type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// One worker's forwarded events.
pub(crate) struct Watch {
    agent: Arc<str>,
    sink: Sink,
    /// Text not yet sent, per item, in the order the items first streamed.
    pending: Mutex<Vec<(ItemId, String)>>,
    stopped: AtomicBool,
}

impl Watch {
    /// Forward `agent`'s events to `sink`, with a thread that flushes text
    /// every [`FLUSH_EVERY`] until [`Self::stop`].
    pub fn start(agent: Arc<str>, sink: Sink) -> Arc<Self> {
        let watch = Arc::new(Self { agent, sink, pending: Mutex::new(Vec::new()), stopped: AtomicBool::new(false) });
        let ticker = Arc::downgrade(&watch);
        let spawned = thread::Builder::new().name("dove-flock-watch".into()).spawn(move || {
            loop {
                thread::sleep(FLUSH_EVERY);
                let Some(watch) = ticker.upgrade() else { return };
                if watch.stopped.load(Ordering::SeqCst) {
                    return;
                }
                watch.flush();
            }
        });
        if let Err(error) = spawned {
            log::warn!("flock: can't start the watch flusher: {error}");
        }
        watch
    }

    /// Forward one of the worker's events: text deltas wait to be merged,
    /// anything else goes at once, after the text before it.
    pub fn event(&self, event: Event) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            Event::TextDelta { id, delta } => match pending.iter_mut().find(|(item, _)| *item == id) {
                Some((_, text)) => text.push_str(&delta),
                None => pending.push((id, delta)),
            },
            other => {
                self.send(&mut pending);
                (self.sink)(Event::Worker { agent: self.agent.clone(), event: Box::new(other) });
            },
        }
    }

    /// Send the text waiting.
    pub fn flush(&self) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        self.send(&mut pending);
    }

    /// The worker ended: send what's left and stop the flusher.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.flush();
    }

    fn send(&self, pending: &mut Vec<(ItemId, String)>) {
        for (id, delta) in pending.drain(..) {
            let event = Event::TextDelta { id, delta };
            (self.sink)(Event::Worker { agent: self.agent.clone(), event: Box::new(event) });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use dove_agent_model::{Item, Status};

    use super::*;

    fn collect() -> (Sink, Arc<Mutex<Vec<Event>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        (Arc::new(move |event| sink_seen.lock().unwrap().push(event)), seen)
    }

    fn delta(id: &str, text: &str) -> Event {
        Event::TextDelta { id: id.into(), delta: text.into() }
    }

    #[test]
    fn deltas_merge_per_item_and_other_events_flush_first() {
        let (sink, seen) = collect();
        let watch = Watch::start("Worker1".into(), sink);
        watch.event(Event::ItemAdded(Item::Assistant { id: "a1".into(), text: "He".into() }));
        for piece in ["l", "l", "o", ",", " world"] {
            watch.event(delta("a1", piece));
        }
        watch.event(delta("t2", "think"));
        watch.event(delta("a1", "!"));
        watch.event(Event::Status(Status::Working));
        watch.stop();
        let seen = seen.lock().unwrap();
        let shown: Vec<(&str, String)> = seen
            .iter()
            .map(|event| {
                let Event::Worker { agent, event } = event else { panic!("unwrapped {event:?}") };
                assert_eq!(&**agent, "Worker1");
                match &**event {
                    Event::TextDelta { id, delta } => (&**id, delta.clone()),
                    Event::ItemAdded(_) => ("added", String::new()),
                    Event::Status(_) => ("status", String::new()),
                    other => panic!("unexpected {other:?}"),
                }
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("added", String::new()),
                ("a1", "llo, world!".to_owned()),
                ("t2", "think".to_owned()),
                ("status", String::new())
            ]
        );
    }

    #[test]
    fn a_pause_flushes_on_the_timer() {
        let (sink, seen) = collect();
        let watch = Watch::start("Worker1".into(), sink);
        watch.event(delta("a1", "partial"));
        let deadline = Instant::now() + Duration::from_secs(2);
        while seen.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "flushed without another event");
        watch.stop();
    }
}
