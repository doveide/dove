//! A review as it is, once: its threads, the texts their anchors count
//! lines of, where it is kept, and the messages agents are still answering.
//!
//! A change can be on show in several places at a time: an agent's change
//! in the Changes pane and in a view of one of its edits, each with a [`ReviewThreads`]
//! on its own diff. They all hold the same [`ReviewDoc`], the one of the
//! [`Store`] the review is kept in ([`ReviewDoc::open`]). Every change to a
//! thread is made here ([`ReviewDoc::edit`]), the views draw what it holds,
//! and none of them keeps threads of its own to write back: there is one
//! review, however many views show it.
//!
//! What follows an agent's work is here too ([`link`](super::link)): a
//! comment that went out is followed until its turn is over whether or not
//! a view is still open, so its answer is never lost to a closed pane, a
//! tab left behind or a pane that moved on to another change. A review with
//! messages out is kept alive until the last of them is answered, then
//! written and let go.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use dove_diff::{Diff, DiffOptions, Side};
use dove_review::{Review, ThreadId, ThreadState};
use gpui_kit::*;

use super::{SAVE_PAUSE, Store, link::Flight, store};
use crate::{agents::AgentSession, changes::Who};

/// What a review tells the views that show it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DocEvent {
    /// The threads changed, or who is writing one of them.
    Changed,
    /// The saved review was read (or there was none to read).
    Loaded,
    /// Something to tell the user in a sentence.
    Notice(SharedString),
}

/// The reviews in use, by where each is kept.
#[derive(Default)]
struct Docs {
    open: Vec<(Store, WeakEntity<ReviewDoc>)>,
    /// The ones with messages out: held until their answers are in.
    answering: Vec<Entity<ReviewDoc>>,
}

impl Global for Docs {}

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
/// (it cannot be found again after a restart). Every view of that change
/// asks here, so they name the same review.
pub(crate) fn agent_store(session: &Entity<AgentSession>, who: &Who, cx: &mut App) -> Store {
    let name = store::agent_review_name(who);
    match session.read(cx).session_id().map(|id| id.to_string()) {
        Some(id) => Store::beside_sessions(&crate::settings::config_dir(), &id, name),
        None => UnsavedReviews::store(session, name, cx),
    }
}

/// Whether the review kept in `store` has a thread: in the review a view
/// has open, else in what was last written.
pub(crate) fn has_threads(store: &Store, cx: &App) -> bool {
    match ReviewDoc::live(store, cx) {
        Some(doc) => !doc.read(cx).review.threads().is_empty(),
        None => store.has_threads(),
    }
}

/// A summary of a message in flight to an agent, for the review bar.
#[derive(Clone)]
pub(crate) struct FlightSummary {
    pub agent: dove_review::Agent,
    pub threads: usize,
    pub sending: bool,
    pub since: std::time::Instant,
    pub working: bool,
    pub session: Entity<AgentSession>,
}

pub(crate) struct ReviewDoc {
    pub(super) review: Arc<Review>,
    /// Per path: the text of the new side the anchors count lines of.
    bases: HashMap<String, Arc<str>>,
    store: Option<Store>,
    /// The saved review was read: nothing is written before, so a slow read
    /// cannot be overwritten by an empty review.
    loaded: bool,
    loading: Option<Task<()>>,
    saving: Option<Task<()>>,
    /// A change to a thread waits for `saving` to write it: a review let go
    /// before then writes it as it goes.
    unsaved: bool,
    /// The session whose agents made the change, for an agent's change.
    pub(super) session: Option<Entity<AgentSession>>,
    /// Where a new agent session starts: the project's folder.
    pub(super) root: PathBuf,
    /// Messages about threads whose answers are still coming.
    pub(super) flights: Vec<Flight>,
    /// Sessions started for agents a thread was addressed to as "another
    /// agent", by the agent's id.
    pub(super) started: HashMap<String, Entity<AgentSession>>,
    /// A repaint once "sending" has had its moment.
    pub(super) sending_timer: Option<Task<()>>,
    /// The view each comment being written is written in: a comment is
    /// written in one view at a time.
    writing: HashMap<ThreadId, EntityId>,
    _released: Subscription,
}

impl EventEmitter<DocEvent> for ReviewDoc {}

impl ReviewDoc {
    /// The review kept in `store`: the one already in use, else read from
    /// it. Without a store (a pull request's pane, whose review is
    /// GitHub's) it is the caller's alone and never written. A review in
    /// use whose session has ended (its chat was closed, then opened
    /// again from history) takes the caller's.
    pub fn open(store: Option<Store>, session: Option<Entity<AgentSession>>, root: PathBuf, cx: &mut App) -> Entity<Self> {
        if let Some(doc) = store.as_ref().and_then(|store| Self::live(store, cx)) {
            if session.is_some() {
                doc.update(cx, |doc, cx| {
                    if doc.session.as_ref().is_none_or(|held| !held.read(cx).is_live()) {
                        doc.session = session;
                    }
                });
            }
            return doc;
        }
        let doc = cx.new(|cx| {
            let mut doc = Self {
                review: Arc::default(),
                bases: HashMap::new(),
                store: store.clone(),
                loaded: false,
                loading: None,
                saving: None,
                unsaved: false,
                session,
                root,
                flights: Vec::new(),
                started: HashMap::new(),
                sending_timer: None,
                writing: HashMap::new(),
                _released: cx.on_release(|this: &mut Self, _| this.write_now()),
            };
            doc.load(cx);
            doc
        });
        if let Some(store) = store {
            let open = &mut cx.default_global::<Docs>().open;
            open.retain(|(_, doc)| doc.upgrade().is_some());
            open.push((store, doc.downgrade()));
        }
        doc
    }

    /// The review of `store` in use now, if any is.
    pub fn live(store: &Store, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Docs>()?.open.iter().find(|(kept, _)| kept.is(store)).and_then(|(_, doc)| doc.upgrade())
    }

    pub fn review(&self) -> &Arc<Review> {
        &self.review
    }

    /// The text `path`'s anchors count lines of.
    pub fn base(&self, path: &str) -> Option<&Arc<str>> {
        self.bases.get(path)
    }

    pub fn bases(&self) -> &HashMap<String, Arc<str>> {
        &self.bases
    }

    /// Whether the saved review has been read.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Read the saved review, off the UI thread.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            self.loaded = true;
            return;
        };
        let read = cx.background_executor().spawn(async move { store.load() });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let saved = read.await;
            let _ = this.update(cx, |this, cx| this.restored(saved, cx));
        }));
    }

    fn restored(&mut self, saved: Result<store::Saved, String>, cx: &mut Context<Self>) {
        self.loaded = true;
        self.loading = None;
        match saved {
            Ok(saved) if self.review.threads().is_empty() => {
                let mut review = saved.review;
                self.bases = saved.bases;
                // No composer is open after a restart: drafts are kept.
                let open: Vec<ThreadId> = review
                    .threads()
                    .iter()
                    .filter(|thread| thread.state == ThreadState::Draft && !thread.kept)
                    .map(|thread| thread.id)
                    .collect();
                for id in open {
                    let _ = review.keep_draft(id);
                }
                // Nothing follows an agent's work across a restart: what it
                // was working on is sent and waits for it again.
                let working: Vec<ThreadId> =
                    review.threads().iter().filter(|thread| thread.state == ThreadState::Working).map(|thread| thread.id).collect();
                for id in working {
                    let _ = review.stop(id);
                }
                self.review = Arc::new(review);
            }
            Ok(_) => log::warn!("review: threads were written before the saved review was read; it is not restored"),
            Err(message) => {
                log::warn!("review: {message}");
                cx.emit(DocEvent::Notice(format!("The saved review could not be read: {message}").into()));
            }
        }
        cx.emit(DocEvent::Changed);
        cx.emit(DocEvent::Loaded);
        cx.notify();
    }

    /// Change the threads. Every view of the review draws the result, and
    /// it is written a moment from now.
    pub fn edit<R>(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Review) -> R) -> R {
        let result = change(Arc::make_mut(&mut self.review));
        self.touched(cx);
        result
    }

    /// A file of the change was deleted, or came back: where its threads
    /// are listed. Nothing a review is written for by itself.
    pub fn mark_removed(&mut self, path: &str, removed: bool, cx: &mut Context<Self>) {
        if self.review.is_file_removed(path) != removed {
            Arc::make_mut(&mut self.review).set_file_removed(path, removed);
            cx.emit(DocEvent::Changed);
            cx.notify();
        }
    }

    /// The threads changed: the views hear of it, and the review is written.
    pub(super) fn touched(&mut self, cx: &mut Context<Self>) {
        let review = &self.review;
        self.writing.retain(|id, _| review.thread(*id).is_some_and(|thread| thread.state == ThreadState::Draft));
        self.save(cx);
        cx.emit(DocEvent::Changed);
        cx.notify();
    }

    /// The threads and texts as they are, to go back to ([`Self::restore`])
    /// when what follows a change fails.
    pub fn state(&self) -> (Arc<Review>, HashMap<String, Arc<str>>) {
        (self.review.clone(), self.bases.clone())
    }

    pub fn restore(&mut self, (review, bases): (Arc<Review>, HashMap<String, Arc<str>>), cx: &mut Context<Self>) {
        self.review = review;
        self.bases = bases;
        self.touched(cx);
    }

    /// `path`'s anchors count lines of `text` from now on (a thread was
    /// started on it, or a suggestion applied to it).
    pub fn set_base(&mut self, path: &str, text: Arc<str>, replace: bool, cx: &mut Context<Self>) {
        if replace || !self.bases.contains_key(path) {
            self.bases.insert(path.to_owned(), text);
            self.save(cx);
        }
    }

    /// `path` holds `text` now, after edit number `edit`: its threads are
    /// remapped from the text their anchors counted lines of, and an
    /// answering agent's edit names the threads whose lines it changed
    /// (those follow the new code and list the edit). Whether threads were
    /// remapped; a second view reporting the same text finds nothing to do.
    pub fn rebase(&mut self, path: &str, text: Arc<str>, edit: u32, cx: &mut Context<Self>) -> bool {
        let Some(base) = self.bases.get(path).cloned() else {
            self.set_base(path, text, false, cx);
            return false;
        };
        if *base == *text {
            return false;
        }
        let diff = Diff::new(&base, &text, &DiffOptions::default());
        let names: Vec<ThreadId> = self
            .answering(path)
            .into_iter()
            .filter(|id| {
                self.review.thread(*id).is_some_and(|thread| {
                    let known = thread.anchor.range.start.min(diff.old_lines().len())..thread.anchor.range.end.min(diff.old_lines().len());
                    matches!(diff.map_range(Side::Old, known), dove_diff::RangeMapping::Changed { .. })
                })
            })
            .collect();
        let moved = Arc::make_mut(&mut self.review).remap(path, &diff, &text, edit, &names);
        if !moved.is_empty() {
            log::info!("review: {} thread(s) of {path} moved with the file", moved.len());
        }
        self.bases.insert(path.to_owned(), text);
        self.touched(cx);
        true
    }

    /// The comment of thread `id` is being written in `view`: any other
    /// view writing it lets go.
    pub fn write_in(&mut self, id: ThreadId, view: EntityId, cx: &mut Context<Self>) {
        if self.writing.insert(id, view) != Some(view) {
            cx.emit(DocEvent::Changed);
        }
    }

    /// The view the comment of thread `id` is being written in.
    pub fn writer(&self, id: ThreadId) -> Option<EntityId> {
        self.writing.get(&id).copied()
    }

    /// Whether any review message is still awaiting an answer.
    pub fn has_flights(&self) -> bool {
        !self.flights.is_empty()
    }

    /// Whether thread `id` already has a message in flight awaiting an answer.
    pub fn has_flight_for(&self, id: ThreadId) -> bool {
        self.flight_of(id).is_some()
    }

    /// The latest in-flight message's summary, for the review bar.
    pub fn latest_flight(&self) -> Option<FlightSummary> {
        let flight = self.flights.last()?;
        let session = flight.worker.as_ref().map_or_else(|| flight.watch.clone(), |(lead, _)| lead.clone());
        Some(FlightSummary {
            agent: flight.agent.clone(),
            threads: flight.threads.len(),
            sending: flight.sending(),
            since: flight.working.unwrap_or(flight.sent),
            working: flight.working.is_some(),
            session,
        })
    }

    /// What the agent answering `id` is doing now and whether it can be stopped.
    pub fn flight_for(&self, id: ThreadId, cx: &App) -> Option<(Option<String>, bool)> {
        let flight = self.flight_of(id)?;
        Some((flight.activity(cx), flight.stoppable()))
    }

    /// Keep the review alive while a message is out, and no longer.
    pub(super) fn hold_while_answering(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity();
        let held = &mut cx.default_global::<Docs>().answering;
        let at = held.iter().position(|doc| doc.entity_id() == me.entity_id());
        match (self.flights.is_empty(), at) {
            (false, None) => held.push(me),
            (true, Some(at)) => {
                held.swap_remove(at);
            }
            _ => {}
        }
    }

    /// Write the review a moment from now.
    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.loaded || self.store.is_none() {
            return;
        }
        self.unsaved = true;
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_PAUSE).await;
            let Ok(Some((store, json, bases))) = this.update(cx, |this, _| {
                this.unsaved = false;
                this.snapshot()
            }) else {
                return;
            };
            let written =
                cx.background_executor().spawn(async move { store.save(&json, &bases).map_err(|err| format!("{store}: {err}")) }).await;
            if let Err(message) = written {
                log::warn!("review: could not save: {message}");
            }
        }));
    }

    /// What is written: where, the review, and the texts of the files that
    /// still have threads.
    fn snapshot(&self) -> Option<(Store, String, HashMap<String, Arc<str>>)> {
        let store = self.store.clone()?;
        let json = self.review.to_json().ok()?;
        let bases = self
            .bases
            .iter()
            .filter(|(path, _)| self.review.threads().iter().any(|thread| &thread.anchor.path == *path))
            .map(|(path, text)| (path.clone(), text.clone()))
            .collect();
        Some((store, json, bases))
    }

    /// The review is let go with a change not yet written: write it.
    fn write_now(&mut self) {
        if self.unsaved
            && let Some((store, json, bases)) = self.snapshot()
            && let Err(err) = store.save(&json, &bases)
        {
            log::warn!("review: could not save: {store}: {err}");
        }
    }
}
