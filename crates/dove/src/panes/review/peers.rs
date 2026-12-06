//! One review in several views.
//!
//! An agent's change can be on show twice: in the Changes pane and in the
//! agent's watch view, each with a [`ReviewThreads`] on its own diff. They
//! name the same [`Store`] ([`agent_store`]), and are the same review while
//! both are open: every change to the threads in one view is the other's
//! before anything else happens ([`ReviewThreads::share`]), a view that
//! opens second starts from what the first holds rather than from what was
//! last written, and the messages still being answered are followed once,
//! by the view that sent them (the others read them from it; when it
//! closes, one of them goes on following).
//!
//! A view reads the others (their flights) but changes them only once its
//! own update is over: an entity being updated cannot be read, and the
//! view that takes the threads reads the one that gave them.

use std::{collections::HashMap, sync::Arc};

use dove_review::{Review, ThreadId, ThreadState};
use gpui_kit::*;

use super::{ReviewThreads, Store, link::Flight, store::agent_review_name};
use crate::{agents::AgentSession, changes::Who};

/// The reviews on show, by where each is kept.
#[derive(Default)]
struct Live(Vec<(Store, WeakEntity<ReviewThreads>)>);

impl Global for Live {}

/// The reviews of agent sessions without a saved id, kept in memory while
/// each session lives, so closing every view of the change and opening it
/// again brings its review back.
#[derive(Default)]
struct UnsavedReviews(Vec<(WeakEntity<AgentSession>, String, Store)>);

impl Global for UnsavedReviews {}

impl UnsavedReviews {
    /// The review named `name` of `session`, made the first time.
    fn store(session: &Entity<AgentSession>, name: &str, cx: &mut App) -> Store {
        let kept = &mut cx.default_global::<Self>().0;
        kept.retain(|(session, ..)| session.upgrade().is_some());
        let id = session.entity_id();
        if let Some((.., store)) = kept.iter().find(|(session, kept, _)| session.entity_id() == id && kept == name) {
            return store.clone();
        }
        let store = Store::in_memory();
        kept.push((session.downgrade(), name.to_owned(), store.clone()));
        store
    }
}

/// Where the review of `who`'s change in `session` is kept: beside dove's
/// sessions by the session's id, or in memory for a session without one
/// (it cannot be found again after a restart). The Changes pane and the
/// watch view both ask here, so a thread written in one is in the other.
pub(crate) fn agent_store(session: &Entity<AgentSession>, who: &Who, cx: &mut App) -> Store {
    let read = session.read(cx);
    let workers_edited = read.worker_edits().iter().any(|edit| !edit.held);
    let name = agent_review_name(who, workers_edited).to_owned();
    let Some(id) = read.session_id().map(|id| id.to_string()) else {
        return UnsavedReviews::store(session, &name, cx);
    };
    let config = crate::settings::config_dir();
    let store = Store::beside_sessions(&config, &id, &name);
    // Everyone's change of a session only its lead edited was kept under
    // a name of its own before the two were one review.
    if *who == Who::Everyone
        && !workers_edited
        && let Err(err) = store.take_over(&Store::beside_sessions(&config, &id, "everyone"))
    {
        log::warn!("review: could not take over the review saved as everyone's: {store}: {err}");
    }
    store
}

impl ReviewThreads {
    /// Count this view among the ones showing its review.
    pub(super) fn join(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let view = cx.weak_entity();
        let live = &mut cx.default_global::<Live>().0;
        live.retain(|(_, view)| view.upgrade().is_some());
        live.push((store, view));
    }

    /// The other views showing this review.
    pub(super) fn peers(&self, cx: &App) -> Vec<Entity<Self>> {
        let (Some(store), Some(live)) = (&self.store, cx.try_global::<Live>()) else {
            return Vec::new();
        };
        live.0
            .iter()
            .filter(|(kept, view)| view.entity_id() != self.me && kept.is(store))
            .filter_map(|(_, view)| view.upgrade())
            .collect()
    }

    /// Start from what another view of this review holds, when one does:
    /// it may be ahead of what was last written. Whether one did.
    pub(super) fn adopt_live(&mut self, cx: &mut Context<Self>) -> bool {
        let held = self.peers(cx).into_iter().find_map(|peer| {
            let peer = peer.read(cx);
            peer.loaded.then(|| (peer.review.clone(), peer.bases.clone()))
        });
        let Some((review, bases)) = held else {
            return false;
        };
        self.adopt(review, bases, cx);
        true
    }

    /// The threads changed here: they are the other views' too, as soon
    /// as this view's update is over.
    pub(super) fn share(&mut self, cx: &mut Context<Self>) {
        if self.peers(cx).is_empty() {
            return;
        }
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            if let Some(this) = this.upgrade() {
                let (peers, review, bases) = {
                    let this = this.read(cx);
                    (this.peers(cx), this.review.clone(), this.bases.clone())
                };
                Self::give(peers, &review, &bases, cx);
            }
        });
    }

    fn give(peers: Vec<Entity<Self>>, review: &Review, bases: &HashMap<String, Arc<str>>, cx: &mut App) {
        for peer in peers {
            peer.update(cx, |peer, cx| peer.adopt(review.clone(), bases.clone(), cx));
        }
    }

    /// Another view's threads, in place of the ones held here. Nothing is
    /// written: the view that changed them writes.
    fn adopt(&mut self, review: Review, bases: HashMap<String, Arc<str>>, cx: &mut Context<Self>) {
        self.review = review;
        self.bases = bases;
        self.loaded = true;
        // What was still being read is older than this.
        let reading = self.loading.take().is_some();
        // A comment being written here stays open while it is still a
        // draft nobody put aside.
        let writing = self.composer.as_ref().map(|composer| composer.thread);
        if let Some(id) = writing
            && !self.review.thread(id).is_some_and(|thread| thread.state == ThreadState::Draft && !thread.kept)
        {
            self.yield_composer(id, cx);
        }
        self.refresh_lanes(cx);
        self.checks.clear();
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.host_changed(None, cx));
        }
        self.tick(cx);
        if reading {
            self.follow_findings(cx);
        }
        cx.notify();
    }

    /// Close the composer on thread `id` here, as it is: another view goes
    /// on with that comment.
    fn yield_composer(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            self.composer = None;
            if let Some(surface) = self.surface() {
                surface.update(cx, |surface, cx| surface.set_commenting(None, cx));
            }
            cx.notify();
        }
    }

    /// A composer opened on thread `id` here: a comment is written in one
    /// view at a time.
    pub(super) fn claim_composer(&self, id: ThreadId, cx: &mut Context<Self>) {
        for peer in self.peers(cx) {
            peer.update(cx, |peer, cx| peer.yield_composer(id, cx));
        }
    }

    /// The messages still being answered, whichever view sent them, oldest
    /// first.
    pub(super) fn flights<'a>(&'a self, cx: &'a App) -> Vec<&'a Flight> {
        let mut flights: Vec<&Flight> = self.flights.iter().collect();
        for peer in self.peers(cx) {
            flights.extend(peer.read(cx).flights.iter());
        }
        flights.sort_by_key(|flight| flight.sent);
        flights
    }

    /// The view following thread `id`'s message, when it is another one.
    pub(super) fn follower_of(&self, id: ThreadId, cx: &App) -> Option<Entity<Self>> {
        self.peers(cx).into_iter().find(|peer| peer.read(cx).flights.iter().any(|flight| flight.threads.contains(&id)))
    }

    /// Nothing waits for an answer on thread `id` any more, in any view.
    pub(super) fn unfollow(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let forget = |flights: &mut Vec<Flight>| {
            for flight in flights.iter_mut() {
                flight.threads.retain(|thread| *thread != id);
            }
            flights.retain(|flight| !flight.threads.is_empty());
        };
        forget(&mut self.flights);
        for peer in self.peers(cx) {
            peer.update(cx, |peer, _| forget(&mut peer.flights));
        }
    }

    /// The session started for agent `id` of a thread, by any view.
    pub(super) fn started_for(&self, id: &str, cx: &App) -> Option<Entity<AgentSession>> {
        self.started.get(id).cloned().or_else(|| self.peers(cx).into_iter().find_map(|peer| peer.read(cx).started.get(id).cloned()))
    }

    /// This view closes: the others have its threads as it leaves them, and
    /// one of them goes on following the messages it sent.
    pub(super) fn hand_over(&mut self, cx: &mut App) {
        let peers = self.peers(cx);
        if self.loaded {
            Self::give(peers.clone(), &self.review, &self.bases, cx);
        }
        if self.flights.is_empty() && self.started.is_empty() {
            return;
        }
        let Some(heir) = peers.into_iter().next() else {
            return;
        };
        let (flights, started) = (std::mem::take(&mut self.flights), std::mem::take(&mut self.started));
        heir.update(cx, |heir, cx| {
            heir.started.extend(started);
            for mut flight in flights {
                flight.follow_from(cx);
                heir.flights.push(flight);
            }
            heir.follow_flights(cx);
        });
    }
}
