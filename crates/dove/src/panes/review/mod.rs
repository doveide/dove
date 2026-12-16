//! Review threads on the Changes surface: comments anchored to lines of a
//! change, written and kept by the user, waiting to go to an agent.
//!
//! The threads are `dove-review`'s model ([`Review`]); this module puts them
//! on the [`DiffSurface`] through its host slots: a marker and a range bar
//! in the lane beside each thread's lines ([`lanes`]), the thread itself as
//! a row of the diff under its last line ([`card`]), a count on fold rows
//! and file headers. Under the surface sits the review bar ([`bar`]), and
//! under the files tree the Threads list ([`list`]).
//!
//! # Anchors across revisions
//!
//! Every file a thread is on has a base: the text of its new side the
//! anchors count lines of. When the change set gives the file a new
//! revision, the new text is diffed against the base with `dove-diff` and
//! the review remaps the file's threads through that diff: kept lines carry
//! their threads, changed ones leave them outdated (see
//! [`Review::remap`]). The base then becomes the new text.
//!
//! # Where a review is kept
//!
//! A git comparison's review lives beside its repository, an agent's
//! change's beside dove's sessions, or in memory for a session with no saved
//! id ([`store`]); each is read when it is first opened and written a
//! moment after each change to a thread. The review itself is one
//! [`ReviewDoc`] per store, whichever views show it ([`doc`]): this
//! module's [`ReviewThreads`] is one view of it, on one diff.
//!
//! # The agents
//!
//! Send (the review bar, `Ctrl Shift Enter`) and Send now (a composer or a
//! pending card, `Ctrl Enter`) deliver one message per agent addressed;
//! the agent's answers, its follow-up edits and a reviewer's findings come
//! back into the threads ([`link`]). An edit to a file while an agent is
//! answering threads on it names those threads, so they follow the code
//! the agent put in their place and list the edit. Apply and Undo on a
//! thread that already went out tell the agent: a steer to drop it, or the
//! comment again.

mod bar;
mod card;
mod doc;
mod lanes;
mod link;
mod list;
mod store;
#[cfg(test)]
mod tests;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dove_agents::Attachment;
use dove_diff::Side;
use dove_review::{Agent, Anchor, Marker, Refused, Review, Sent, ThreadFilter, ThreadId, ThreadState, Timestamp};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::*;

use crate::{
    actions::secondary,
    agents::{AgentSession, AgentStore},
    changes::{Actions, ChangeSet, ChangeSetEvent, FileId, FileStatus, SideText, Span},
    chrome::confirm::Confirm,
    motion,
    panes::{
        agent::composer::{Composer as AgentComposer, ComposerDeps, ComposerEvent, SteerBox},
        diff_surface::{DiffSurface, HostLine, HostSlots, KeepEverything, LaneCell},
    },
};
pub(crate) use bar::clock;
pub(crate) use card::{SPLIT_CODE, Tone, UNIFIED_CODE, action, badge};
pub(crate) use doc::{DocEvent, ReviewDoc, agent_store, has_threads};
use lanes::{LaneIndex, marker_line};
pub(crate) use link::{NEW_SESSION, agent_id, author_of};
pub(crate) use store::Store;

/// The review's keys: they work anywhere in the Changes pane.
pub(crate) const REVIEW_CONTEXT: &str = "DoveReview";
/// A comment being written.
pub(crate) const COMPOSER_CONTEXT: &str = "DoveReviewComposer";
/// The Threads list under the files tree.
const LIST_CONTEXT: &str = "DoveThreads";

/// How long after a change to a thread the review is written.
const SAVE_PAUSE: Duration = Duration::from_millis(250);
/// Markers fade in; the lane's add button fades and grows in.
const MARKER_FADE: Duration = Duration::from_millis(120);
const HOVER_FADE: Duration = Duration::from_millis(90);
/// The composer's content fades in.
const COMPOSER_FADE: Duration = Duration::from_millis(120);
/// A thread jumped to flashes and fades.
const FLASH_FADE: Duration = Duration::from_millis(600);
/// A working marker's disc breathes at this pace.
const BREATH: Duration = Duration::from_millis(1200);

actions!(
    dove_review,
    [
        /// Comment on the selected lines, the line under the pointer, or
        /// the change the keys are on.
        CommentHere,
        /// Go to the next thread.
        NextThread,
        /// Go to the previous thread.
        PreviousThread,
        /// Resolve the thread here, or reopen it.
        ToggleResolved,
        /// Apply the suggestion you wrote in the thread here.
        ApplySuggestion,
        /// Add a suggested replacement to the comment being written.
        Suggest,
        /// Close the composer and keep the draft.
        CloseComposer,
        /// Edit the pending comment here, go on with the kept draft, or
        /// write in the thread the agent has.
        EditThread,
        /// Send the review: one message per agent addressed.
        SendReview,
        /// Threads list: the row above.
        SelectPrevious,
        /// Threads list: the row below.
        SelectNext,
        /// Threads list: go to the selected thread.
        OpenSelected,
    ]
);

/// The review's keys.
pub fn register(cx: &mut App) {
    let review = Some(REVIEW_CONTEXT);
    let composer_input = Some("DoveReviewComposer > Input");
    cx.bind_keys([
        KeyBinding::new("c", CommentHere, review),
        KeyBinding::new("f7", NextThread, review),
        KeyBinding::new("shift-f7", PreviousThread, review),
        KeyBinding::new("alt-r", ToggleResolved, review),
        KeyBinding::new(secondary!("alt-enter"), ApplySuggestion, review),
        KeyBinding::new("r", EditThread, review),
        KeyBinding::new("alt-s", Suggest, Some(COMPOSER_CONTEXT)),
        KeyBinding::new("escape", CloseComposer, composer_input),
        KeyBinding::new(secondary!("alt-enter"), ApplySuggestion, composer_input),
        KeyBinding::new("up", SelectPrevious, Some(LIST_CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(LIST_CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(LIST_CONTEXT)),
    ]);
    // Single keys are characters in a field: the review's anywhere in the
    // pane, the diff's inside a composer (it sits among the diff's rows).
    cx.bind_keys(TYPED_KEYS.iter().map(|key| KeyBinding::new(key, NoAction, Some("DoveReview > Input"))));
    cx.bind_keys(crate::panes::diff_surface::TYPED_KEYS.iter().map(|key| KeyBinding::new(key, NoAction, Some(COMPOSER_CONTEXT))));
    // The field handles Enter itself (the comment joins the review; Cmd/Ctrl
    // Enter sends it now); what it hands on goes no further than the
    // composer: not to the diff, where Enter edits the file.
    cx.bind_keys(["enter", secondary!("enter")].map(|key| KeyBinding::new(key, NoAction, Some(COMPOSER_CONTEXT))));
    cx.bind_keys([KeyBinding::new(secondary!("shift-enter"), SendReview, review)]);
}

/// The review's keys that are also characters to type.
const TYPED_KEYS: [&str; 2] = ["c", "r"];

/// What the review tells the pane.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReviewEvent {
    /// Something to tell the user in a sentence.
    Notice(SharedString),
    /// Show the agent's own chat ("Watch Worker"): a session's, or the
    /// worker of that lead by name.
    Watch(Entity<AgentSession>, Option<Arc<str>>),
}

/// The comment being written: its text, and the suggestion's.
struct Composer {
    thread: ThreadId,
    body: Entity<TextareaState>,
    suggestion: Option<Entity<TextareaState>>,
    shown: Instant,
    _subscriptions: Vec<Subscription>,
}

/// Whether a thread's suggestion can be applied, worked out once per
/// change to the review.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ApplyCheck {
    /// Apply would go through.
    Ready,
    /// Applied; Undo would go through, or why not.
    Applied(Result<(), Refused>),
    /// The lines changed under it: "Can't apply".
    Changed(Refused),
    /// Apply is there, disabled, for this reason.
    Unavailable(SharedString),
}

/// The threads of the change a view shows (the Changes pane, or another
/// view of the same change), on that view's diff. The review is the [`ReviewDoc`]'s;
/// what is here is how this view draws it and what is being written in it.
pub(crate) struct ReviewThreads {
    /// This entity, to tell it from the other views of its review.
    me: EntityId,
    set: Entity<ChangeSet>,
    surface: WeakEntity<DiffSurface>,
    /// The review, which every view of it shares.
    doc: Entity<ReviewDoc>,
    /// The threads as the review last had them: what this view draws.
    /// Never changed here ([`Self::edit`] changes the review's own).
    review: Arc<Review>,
    /// What the saved review held is drawn, and the reviewers followed.
    ready: bool,
    paths: HashMap<FileId, SharedString>,
    ids: HashMap<String, FileId>,
    lanes: HashMap<(FileId, Side), LaneIndex>,
    /// The rows of each file, as the surface reads them.
    rows: Rc<RefCell<HashMap<FileId, Vec<HostLine>>>>,
    composer: Option<Composer>,
    /// Closed threads shown as whole cards rather than one line.
    opened: HashSet<ThreadId>,
    /// The thread the keys and the Threads list are on.
    current: Option<ThreadId>,
    filter: ThreadFilter,
    flash: Option<(ThreadId, Instant)>,
    /// When each thread's marker last changed, for its fade.
    born: HashMap<ThreadId, (Marker, Instant)>,
    /// The lane cell the add button is on, and since when.
    hover: Option<(FileId, Side, usize, Instant)>,
    /// Apply checks of this generation of the review.
    checks: HashMap<ThreadId, ApplyCheck>,
    list_focus: FocusHandle,
    list_scroll: ScrollHandle,
    syncs: HashMap<FileId, Task<()>>,
    /// The field under a sent thread: add to it, steer, or reply, with
    /// attachments as in a chat; with the placeholder it shows.
    replies: HashMap<ThreadId, (Entity<AgentComposer>, Subscription, String)>,
    /// The messages of the change's session read for a reviewer's results.
    findings_read: usize,
    _findings: Option<Subscription>,
    /// A repaint a second while an agent works (the bar's timer).
    ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewEvent> for ReviewThreads {}

/// The time now, as the model stores it.
pub(crate) fn now() -> Timestamp {
    Timestamp(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as i64))
}

/// What a reply of attachments alone says in its thread: "Attached
/// shot.png, notes.md".
fn attachment_note(attachments: &[Attachment]) -> String {
    let names: Vec<String> = attachments
        .iter()
        .map(|attachment| {
            attachment.path.file_name().map_or_else(|| attachment.path.display().to_string(), |name| name.to_string_lossy().into_owned())
        })
        .collect();
    format!("Attached {}", names.join(", "))
}

pub(crate) fn to_review_side(side: Side) -> dove_review::Side {
    match side {
        Side::Old => dove_review::Side::Old,
        Side::New => dove_review::Side::New,
    }
}

pub(crate) fn to_diff_side(side: dove_review::Side) -> Side {
    match side {
        dove_review::Side::Old => Side::Old,
        dove_review::Side::New => Side::New,
    }
}

impl ReviewThreads {
    pub fn new(set: Entity<ChangeSet>, surface: &Entity<DiffSurface>, store: Option<Store>, root: PathBuf, cx: &mut Context<Self>) -> Self {
        let session = set.read(cx).agent_session().map(|(session, _)| session.clone());
        let doc = ReviewDoc::open(store, session, root, cx);
        let subscriptions = vec![
            cx.subscribe(&set, Self::on_set),
            cx.subscribe(&doc, Self::on_doc),
            // The bar's "sending" and what a working agent is doing.
            cx.observe(&doc, |this, _, cx| {
                this.tick(cx);
                cx.notify();
            }),
            cx.on_release(Self::released),
        ];
        let mut this = Self {
            me: cx.entity_id(),
            set,
            surface: surface.downgrade(),
            review: doc.read(cx).review().clone(),
            doc,
            ready: false,
            paths: HashMap::new(),
            ids: HashMap::new(),
            lanes: HashMap::new(),
            rows: Rc::default(),
            composer: None,
            opened: HashSet::new(),
            current: None,
            filter: ThreadFilter::All,
            flash: None,
            born: HashMap::new(),
            hover: None,
            checks: HashMap::new(),
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            syncs: HashMap::new(),
            replies: HashMap::new(),
            findings_read: 0,
            _findings: None,
            ticker: None,
            _subscriptions: subscriptions,
        };
        this.index_files(cx);
        // Reviewer findings are read once the saved review is in: threads
        // made before it would keep it from being restored.
        this.loaded(cx);
        this
    }

    /// The surface's host slots, drawing this review's threads.
    pub fn host_slots(&self, this: WeakEntity<Self>) -> HostSlots {
        let rows = self.rows.clone();
        let (row, lane, fold, header) = (this.clone(), this.clone(), this.clone(), this);
        HostSlots {
            rows: Rc::new(move |file, _| rows.borrow().get(&file).cloned().unwrap_or_default()),
            row: Rc::new(move |key, room, window, cx| {
                row.upgrade()
                    .map_or_else(|| div().into_any_element(), |this| this.update(cx, |this, cx| this.card(ThreadId(key), room, window, cx)))
            }),
            lane: Rc::new(move |cell, window, cx| lane.upgrade().and_then(|this| this.update(cx, |this, cx| this.lane(cell, window, cx)))),
            fold: Rc::new(move |file, lines, window, cx| {
                fold.upgrade().and_then(|this| this.update(cx, |this, cx| this.fold(file, lines, window, cx)))
            }),
            header: Rc::new(move |file, window, cx| {
                header.upgrade().and_then(|this| this.update(cx, |this, cx| this.badge(file, window, cx)))
            }),
        }
    }

    pub fn review(&self) -> &Review {
        &self.review
    }

    /// The review this is a view of.
    #[cfg(test)]
    pub fn doc(&self) -> &Entity<ReviewDoc> {
        &self.doc
    }

    /// Whether something is being written in this view: a comment, or an
    /// answer in the field under a thread.
    pub fn is_writing(&self, window: &Window, cx: &App) -> bool {
        self.composer.is_some() || self.replies.values().any(|(field, ..)| field.focus_handle(cx).contains_focused(window, cx))
    }

    /// Change the review's threads; this view draws the result at once,
    /// the others as soon as its update is over.
    fn edit<R>(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Review) -> R) -> R {
        let result = self.doc.update(cx, |doc, cx| doc.edit(cx, change));
        self.review = self.doc.read(cx).review().clone();
        result
    }

    fn on_doc(&mut self, _: Entity<ReviewDoc>, event: &DocEvent, cx: &mut Context<Self>) {
        match event {
            DocEvent::Notice(text) => cx.emit(ReviewEvent::Notice(text.clone())),
            DocEvent::Loaded => self.loaded(cx),
            DocEvent::Changed => self.took(cx),
        }
    }

    /// The review changed: draw what it holds now. A change this view made
    /// is drawn already.
    fn took(&mut self, cx: &mut Context<Self>) {
        let (review, writer) = {
            let doc = self.doc.read(cx);
            (doc.review().clone(), self.composer.as_ref().and_then(|composer| doc.writer(composer.thread)))
        };
        let drawn = Arc::ptr_eq(&self.review, &review);
        self.review = review;
        // A comment being written here stays open while it is still a
        // draft and no other view took it up.
        if let Some(id) = self.composer.as_ref().map(|composer| composer.thread)
            && !(writer == Some(self.me) && self.review.thread(id).is_some_and(|thread| thread.state == ThreadState::Draft))
        {
            self.composer = None;
            if let Some(surface) = self.surface() {
                surface.update(cx, |surface, cx| surface.set_commenting(None, cx));
            }
        } else if drawn {
            return;
        }
        self.refresh_lanes(cx);
        self.checks.clear();
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.host_changed(None, cx));
        }
        self.tick(cx);
        cx.notify();
    }

    /// This view closes with a comment being written: a draft with words
    /// in it is kept as one line, an empty one goes.
    fn released(&mut self, cx: &mut App) {
        let Some(id) = self.composer.take().map(|composer| composer.thread) else {
            return;
        };
        let me = self.me;
        self.doc.update(cx, |doc, cx| {
            if doc.writer(id) != Some(me) || !doc.review().thread(id).is_some_and(|thread| thread.state == ThreadState::Draft) {
                return;
            }
            doc.edit(cx, |review| {
                let empty = review
                    .thread(id)
                    .and_then(|thread| thread.comments.last())
                    .is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none());
                if empty {
                    let _ = review.discard(id);
                } else {
                    let _ = review.keep_draft(id);
                }
            });
        });
    }

    /// How many threads `path` has, and whether one of them waits for the
    /// user's check.
    pub fn count_on(&self, path: &str) -> (usize, bool) {
        self.review
            .threads()
            .iter()
            .filter(|thread| thread.anchor.path == path)
            .fold((0, false), |(count, check), thread| (count + 1, check || thread.state == ThreadState::ToCheck))
    }

    fn surface(&self) -> Option<Entity<DiffSurface>> {
        self.surface.upgrade()
    }

    fn notice(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        cx.emit(ReviewEvent::Notice(text.into()));
    }

    /// Whether a message to `agent` can go now, and if not, why.
    fn reachable(&self, agent: &Agent, cx: &App) -> Result<(), SharedString> {
        self.doc.read(cx).reachable(agent, cx)
    }

    /// Deliver `message` ([`ReviewDoc::deliver`]): the review follows the
    /// agent's answer, whatever becomes of this view.
    fn deliver(
        &mut self,
        message: dove_review::Outgoing,
        follow: bool,
        attachments: Vec<Attachment>,
        cx: &mut Context<Self>,
    ) -> Result<(), SharedString> {
        let delivered = self.doc.update(cx, |doc, cx| doc.deliver(message, follow, attachments, cx));
        self.review = self.doc.read(cx).review().clone();
        delivered
    }

    /// Stop the agent working on thread `id`: its turn is cancelled and
    /// the threads it was on are open again.
    fn stop_agent(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        self.doc.update(cx, |doc, cx| doc.stop_agent(id, cx));
        self.review = self.doc.read(cx).review().clone();
        self.changed(None, cx);
    }

    /// The path and id of every file of the change.
    fn index_files(&mut self, cx: &mut Context<Self>) {
        let files: Vec<(FileId, SharedString, bool)> =
            self.set.read(cx).files().iter().map(|file| (file.id, file.display.clone(), file.status == FileStatus::Deleted)).collect();
        self.paths = files.iter().map(|(id, path, _)| (*id, path.clone())).collect();
        self.ids = files.iter().map(|(id, path, _)| (path.to_string(), *id)).collect();
        self.doc.update(cx, |doc, cx| {
            for (_, path, removed) in &files {
                doc.mark_removed(path, *removed, cx);
            }
        });
        self.review = self.doc.read(cx).review().clone();
    }

    /// Once the saved review is read: draw it, anchor it on what the files
    /// hold now, and follow the reviewers.
    fn loaded(&mut self, cx: &mut Context<Self>) {
        if self.ready || !self.doc.read(cx).loaded() {
            return;
        }
        self.ready = true;
        self.index_files(cx);
        self.changed(None, cx);
        // The files may have moved on since: anchor on what they hold now.
        // While part of an agent's change is shown, the threads stay
        // counted on the whole of it (as in `on_set`).
        if !self.set.read(cx).shows_part() {
            let files: Vec<FileId> = self.ids.values().copied().collect();
            for file in files {
                self.sync_file(file, cx);
            }
        }
        self.follow_findings(cx);
    }

    fn on_set(&mut self, _: Entity<ChangeSet>, event: &ChangeSetEvent, cx: &mut Context<Self>) {
        let ChangeSetEvent::Files { added, changed, .. } = event else {
            return;
        };
        self.index_files(cx);
        // While part of an agent's change is shown (one edit opened from a
        // thread, a range), the threads stay counted on the whole of it.
        if !self.set.read(cx).shows_part() {
            for &file in added.iter().chain(changed) {
                self.sync_file(file, cx);
            }
        }
        self.refresh_lanes(cx);
        cx.notify();
    }

    /// Bring the threads of `file` up to its current text.
    fn sync_file(&mut self, file: FileId, cx: &mut Context<Self>) {
        let Some(path) = self.paths.get(&file).map(|path| path.to_string()) else {
            return;
        };
        if !self.review.threads().iter().any(|thread| thread.anchor.path == path) {
            return;
        }
        let texts = self.set.update(cx, |set, cx| set.load_texts(file, cx));
        let task = cx.spawn(async move |this, cx| {
            let Ok(texts) = texts.await else {
                return;
            };
            let text: Arc<str> = match texts.new {
                SideText::Text(text) => text,
                SideText::Absent => Arc::from(""),
                SideText::Unknown | SideText::Binary { .. } => return,
            };
            let _ = this.update(cx, |this, cx| {
                // An agent's edit keeps the number it has in the change.
                let edit = this.set.read(cx).last_edit_of(file).map(|edit| u32::try_from(edit).unwrap_or(u32::MAX));
                this.rebase(Some(file), &path, text, edit, cx);
            });
        });
        self.syncs.insert(file, task);
    }

    /// `path` holds `text` now, after edit number `edit` (the next one when
    /// `None`): the review remaps its threads from the base to it.
    fn rebase(&mut self, file: Option<FileId>, path: &str, text: Arc<str>, edit: Option<u32>, cx: &mut Context<Self>) {
        // What Apply and Undo offer is worked out against the file as it is.
        self.checks.clear();
        let edit = edit.unwrap_or_else(|| self.next_edit(cx));
        let moved = self.doc.update(cx, |doc, cx| doc.rebase(path, text, edit, cx));
        self.review = self.doc.read(cx).review().clone();
        if !moved {
            cx.notify();
            return;
        }
        // A composer stays on its lines.
        if let Some(composer) = &self.composer
            && let Some(thread) = self.review.thread(composer.thread)
            && thread.anchor.path == path
        {
            let commenting = file.map(|file| (file, to_diff_side(thread.anchor.side), thread.anchor.range.clone()));
            if let Some(surface) = self.surface() {
                surface.update(cx, |surface, cx| surface.set_commenting(commenting, cx));
            }
        }
        self.changed(file, cx);
    }

    /// The number of the last edit anchors count lines after.
    fn edit_count(&self, cx: &App) -> u32 {
        let threads = self
            .review
            .threads()
            .iter()
            .flat_map(|thread| {
                [
                    Some(thread.anchor.edit),
                    thread.applied.as_ref().map(|applied| applied.edit),
                    thread.outdated.as_ref().map(|outdated| outdated.edit),
                ]
            })
            .flatten()
            .max()
            .unwrap_or(0);
        let agent = self.set.read(cx).range().map_or(0, |range| u32::try_from(range.last).unwrap_or(u32::MAX));
        threads.max(agent)
    }

    fn next_edit(&self, cx: &App) -> u32 {
        self.edit_count(cx) + 1
    }

    /// The threads changed: the lane, the rows, the counts of this view.
    fn changed(&mut self, file: Option<FileId>, cx: &mut Context<Self>) {
        self.refresh_lanes(cx);
        self.checks.clear();
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.host_changed(file, cx));
        }
        self.tick(cx);
        cx.notify();
    }

    /// Lay the threads out again: the lane's index, and the rows the
    /// surface asks for (it asks while laying out, which can happen inside
    /// this entity's own update, so it reads them from a shared copy).
    /// While only part of an agent's change is shown the threads are not:
    /// their lines are counted on the whole change.
    fn refresh_lanes(&mut self, cx: &App) {
        let mut by_lane: HashMap<(FileId, Side), Vec<(ThreadId, Marker, Range<usize>)>> = HashMap::new();
        let mut rows: HashMap<FileId, Vec<HostLine>> = HashMap::new();
        let started = Instant::now();
        let hidden = self.set.read(cx).shows_part();
        for thread in self.review.threads().iter().filter(|_| !hidden) {
            let marker = thread.marker();
            match self.born.get(&thread.id) {
                Some((born, _)) if *born == marker => {}
                _ => {
                    self.born.insert(thread.id, (marker, started));
                }
            }
            if let Some(&file) = self.ids.get(&thread.anchor.path) {
                let side = to_diff_side(thread.anchor.side);
                by_lane.entry((file, side)).or_default().push((thread.id, marker, thread.anchor.range.clone()));
                // A thread's row hangs under the last line of its range.
                rows.entry(file).or_default().push(HostLine {
                    side,
                    line: marker_line(&thread.anchor.range),
                    key: thread.id.0,
                    height: self.estimate(thread),
                });
            }
        }
        let review = &self.review;
        self.born.retain(|id, _| review.thread(*id).is_some());
        self.opened.retain(|id| review.thread(*id).is_some_and(|thread| thread.state.is_closed()));
        // A thread's field goes once nothing more can be said in it.
        self.replies.retain(|id, _| {
            review.thread(*id).is_some_and(|thread| matches!(thread.state, ThreadState::Open | ThreadState::Working | ThreadState::ToCheck))
        });
        self.lanes = by_lane.into_iter().map(|(lane, threads)| (lane, LaneIndex::new(threads))).collect();
        *self.rows.borrow_mut() = rows;
    }
    /// Who a new comment on `path` goes to: the agent whose change this is
    /// (for everyone's change, the worker that edited the file last, else
    /// the lead), else a new Flock session.
    fn address(&self, path: Option<&str>, cx: &App) -> Agent {
        let set = self.set.read(cx);
        if let Some((session, who)) = set.agent_session() {
            let lead = session.read(cx).info().name.to_string();
            let edited_by = path
                .and_then(|path| self.ids.get(path))
                .and_then(|&file| set.file(file))
                .map(|file| file.agents.as_slice())
                .unwrap_or_default();
            let name = link::author_of(who, edited_by, &lead);
            return Agent::new(link::agent_id(session, name, cx), name);
        }
        Agent::new(link::NEW_SESSION, dove_agents::native::NAME)
    }

    /// The agents a thread on `path` can be addressed to: the one whose
    /// change it is and its lead, then a new Flock session when Flock can
    /// start.
    fn agents(&self, path: &str, cx: &App) -> Vec<(Agent, &'static str)> {
        let mut agents = Vec::new();
        if let Some((session, _)) = self.set.read(cx).agent_session() {
            let author = self.address(Some(path), cx);
            let lead = session.read(cx).info().name.to_string();
            let lead = Agent::new(link::agent_id(session, &lead, cx), lead);
            if lead.id != author.id {
                agents.push((author, "In this change"));
            }
            agents.push((lead, "In this change"));
        }
        if AgentStore::read_global(cx).startable().is_some() {
            agents.push((Agent::new(link::NEW_SESSION, dove_agents::native::NAME), "A new session"));
        }
        agents
    }

    fn address_to(&mut self, id: ThreadId, agent: Agent, cx: &mut Context<Self>) {
        match self.edit(cx, |review| review.address_to(id, agent)) {
            Ok(()) => self.changed(self.file_of(id), cx),
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    fn file_of(&self, id: ThreadId) -> Option<FileId> {
        self.ids.get(&self.review.thread(id)?.anchor.path).copied()
    }

    /// Comment on `lines` of `side` of `file`. A press on a line whose
    /// marker is there opens that thread instead.
    pub fn comment_on(&mut self, file: FileId, side: Side, lines: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if lines.len() == 1
            && let Some((thread, _)) = self.lanes.get(&(file, side)).and_then(|lane| lane.look(lines.start).marker)
        {
            self.open_thread(thread, window, cx);
            return;
        }
        let Some(path) = self.paths.get(&file).map(|path| path.to_string()) else {
            return;
        };
        let Some(texts) = self.set.read(cx).texts(file).cloned() else {
            // Not read yet: read it, then comment.
            let read = self.set.update(cx, |set, cx| set.load_texts(file, cx));
            cx.spawn_in(window, async move |this, cx| {
                if read.await.is_ok() {
                    let _ = this.update_in(cx, |this, window, cx| this.comment_on(file, side, lines, window, cx));
                }
            })
            .detach();
            return;
        };
        let text_of = |side: &SideText| match side {
            SideText::Text(text) => Some(text.clone()),
            SideText::Absent => Some(Arc::from("")),
            SideText::Unknown | SideText::Binary { .. } => None,
        };
        let (Some(text), new) = (text_of(if side == Side::Old { &texts.old } else { &texts.new }), text_of(&texts.new)) else {
            self.notice("There are no lines to comment on here.", cx);
            return;
        };
        self.close_composer(window, cx);
        let anchor = Anchor::capture(path.clone(), to_review_side(side), lines, &text, self.edit_count(cx));
        let to = self.address(Some(&path), cx);
        // The id is the review's next one as it is now, whatever another
        // view added since this one last drew it.
        let started = self.edit(cx, |review| {
            let id = review.next_id();
            review.start_draft(id, anchor, to, now()).map(|_| id)
        });
        let id = match started {
            Ok(id) => id,
            Err(refused) => return self.notice(refused.to_string(), cx),
        };
        if let Some(new) = new {
            self.doc.update(cx, |doc, cx| doc.set_base(&path, new, false, cx));
        }
        self.current = Some(id);
        self.open_composer(id, window, cx);
        self.changed(Some(file), cx);
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| {
                surface.show_host_row(file, id.0, cx);
                surface.host_opened(file, id.0, cx);
            });
        }
    }

    /// Scroll the card of `id` into view: a composer opened off screen
    /// (under a tall card on the same line) would take keys out of sight.
    fn show_card(&self, id: ThreadId, cx: &mut Context<Self>) {
        if let (Some(file), Some(surface)) = (self.file_of(id), self.surface()) {
            surface.update(cx, |surface, cx| surface.show_host_row(file, id.0, cx));
        }
    }

    /// Open a thread from its marker: a kept draft's composer, a closed
    /// thread's whole card (or its one line again).
    fn open_thread(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.review.thread(id) else {
            return;
        };
        self.current = Some(id);
        match thread.state {
            ThreadState::Draft => self.continue_draft(id, window, cx),
            state if state.is_closed() => {
                if !self.opened.remove(&id) {
                    self.opened.insert(id);
                }
                self.changed(self.file_of(id), cx);
            }
            _ => {
                self.flash = Some((id, Instant::now()));
                cx.notify();
            }
        }
    }

    fn open_composer(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.review.thread(id) else {
            return;
        };
        let body_text = thread.comments.last().map(|comment| comment.body.clone()).unwrap_or_default();
        let suggestion_text = thread.own_suggestion().map(|suggestion| suggestion.text.clone());
        let name = thread.addressed_to.as_ref().map_or_else(|| "the agent".to_string(), |agent| agent.name.clone());
        let commenting =
            self.ids.get(&thread.anchor.path).map(|&file| (file, to_diff_side(thread.anchor.side), thread.anchor.range.clone()));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).placeholder(format!("Tell {name} what to change\u{2026}"))
        });
        body.update(cx, |input, cx| input.set_value(body_text, window, cx));
        let subscription = cx.subscribe_in(&body, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let value = input.read(cx).value().to_string();
                if this.edit(cx, |review| review.edit_body(id, value)).is_ok() {
                    cx.notify();
                }
            }
            InputEvent::PressEnter { secondary: false, shift: false } => this.add_to_review(id, window, cx),
            InputEvent::PressEnter { secondary: true, .. } => this.send_now(id, window, cx),
            _ => {}
        });
        self.composer =
            Some(Composer { thread: id, body: body.clone(), suggestion: None, shown: Instant::now(), _subscriptions: vec![subscription] });
        // A comment is written in one view at a time: this one, now.
        let me = self.me;
        self.doc.update(cx, |doc, cx| doc.write_in(id, me, cx));
        if let Some(text) = suggestion_text {
            self.open_suggestion(id, text, false, window, cx);
        }
        body.update(cx, |input, cx| input.focus(window, cx));
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.set_commenting(commenting, cx));
        }
    }

    /// The suggestion's field in the composer of `id`.
    fn open_suggestion(&mut self, id: ThreadId, text: String, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 24));
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        let subscription = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                if this.edit(cx, |review| review.set_suggestion(id, Some(value))).is_ok() {
                    this.checks.remove(&id);
                    cx.notify();
                }
            }
        });
        if let Some(composer) = self.composer.as_mut().filter(|composer| composer.thread == id) {
            composer.suggestion = Some(input.clone());
            composer._subscriptions.push(subscription);
        }
        if focus {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Close the composer: a draft with something in it stays as one line,
    /// an empty one goes.
    fn close_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let id = composer.thread;
        let file = self.file_of(id);
        if let Some(thread) = self.review.thread(id)
            && thread.state == ThreadState::Draft
        {
            let empty = thread.comments.last().is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none());
            if empty {
                let _ = self.edit(cx, |review| review.discard(id));
            } else {
                let _ = self.edit(cx, |review| review.keep_draft(id));
            }
        }
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| {
                surface.set_commenting(None, cx);
                surface.focus_handle(cx).focus(window, cx);
            });
        }
        self.changed(file, cx);
    }

    /// Enter in the composer: the comment joins the review.
    fn add_to_review(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        match self.edit(cx, |review| review.add_to_review(id)) {
            Ok(_) => {
                self.composer = None;
                let file = self.file_of(id);
                if let Some(surface) = self.surface() {
                    surface.update(cx, |surface, cx| {
                        surface.set_commenting(None, cx);
                        surface.focus_handle(cx).focus(window, cx);
                    });
                }
                self.changed(file, cx);
            }
            Err(Refused::EmptyComment(_)) => {}
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Deliver what a send produced. Every agent was checked to be
    /// reachable first, so a message that still cannot go is told, not
    /// hidden.
    fn dispatch(&mut self, sent: Sent, follow: bool, cx: &mut Context<Self>) {
        self.dispatch_with(sent, follow, Vec::new(), cx);
    }

    /// [`Self::dispatch`], `attachments` going with each message.
    fn dispatch_with(&mut self, sent: Sent, follow: bool, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        for message in sent.messages {
            if let Err(why) = self.deliver(message, follow, attachments.clone(), cx) {
                self.notice(why, cx);
            }
        }
        self.changed(None, cx);
    }

    /// Send the review (Ctrl Shift Enter): one message per agent addressed.
    /// When pending comments are outdated, ask first.
    pub fn send_review(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.review.pending_by_agent();
        if agents.is_empty() {
            return;
        }
        if let Some(why) = agents.iter().find_map(|(agent, _)| self.reachable(agent, cx).err()) {
            return self.notice(why, cx);
        }
        match self.edit(cx, |review| review.send_review(confirmed)) {
            Ok(sent) => self.dispatch(sent, true, cx),
            Err(Refused::PendingOutdated { count }) => {
                let question = if count == 1 {
                    "1 pending comment is outdated: its lines changed. Send anyway?".to_string()
                } else {
                    format!("{count} pending comments are outdated: their lines changed. Send anyway?")
                };
                let answer = Confirm::new(question).choice("Send").cancel("Cancel").ask(window, cx);
                let this = cx.weak_entity();
                window
                    .spawn(cx, async move |cx| {
                        if let Some(0) = answer.await {
                            let _ = this.update_in(cx, |this, window, cx| this.send_review(true, window, cx));
                        }
                    })
                    .detach();
            }
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Send one comment now (Ctrl Enter): the one being written, or a
    /// pending one.
    fn send_now(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(to) = self.review.thread(id).and_then(|thread| thread.addressed_to.clone()) else {
            return;
        };
        if let Err(why) = self.reachable(&to, cx) {
            return self.notice(why, cx);
        }
        match self.edit(cx, |review| review.send_now(id)) {
            Ok(sent) => {
                if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
                    self.composer = None;
                    if let Some(surface) = self.surface() {
                        surface.update(cx, |surface, cx| {
                            surface.set_commenting(None, cx);
                            surface.focus_handle(cx).focus(window, cx);
                        });
                    }
                }
                self.dispatch(sent, true, cx);
            }
            Err(Refused::EmptyComment(_)) => {}
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// The field under a sent thread: what is in it goes to the agent at
    /// once. Before the agent starts it joins the comment, while it works
    /// it steers it, and once it answered it is a reply that sends the
    /// thread back.
    fn send_reply(&mut self, id: ThreadId, text: String, attachments: Vec<Attachment>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, ..)) = self.replies.get(&id) else {
            return;
        };
        let input = input.clone();
        let text = text.trim().to_string();
        let refused = |this: &mut Self, why: Option<String>, window: &mut Window, cx: &mut Context<Self>| {
            input.update(cx, |input, cx| input.restore(text.clone(), attachments.clone(), window, cx));
            if let Some(why) = why {
                this.notice(why, cx);
            }
        };
        let Some(to) = self.review.thread(id).and_then(|thread| thread.addressed_to.clone()) else {
            return refused(self, None, window, cx);
        };
        if let Err(why) = self.reachable(&to, cx) {
            return refused(self, Some(why.to_string()), window, cx);
        }
        // The thread keeps the words; the files go to the agent with them.
        let said = if text.is_empty() { attachment_note(&attachments) } else { text.clone() };
        // An answer is still awaited: the words join it.
        let awaited = self.doc.read(cx).flight_of(id).is_some();
        match self.edit(cx, |review| review.reply(id, said, now())) {
            Ok(sent) => {
                self.replies.remove(&id);
                self.dispatch_with(sent, !awaited, attachments.clone(), cx);
            }
            Err(why) => refused(self, Some(why.to_string()), window, cx),
        }
    }

    /// The field under thread `id`, made the first time it is shown. Its
    /// placeholder follows the thread's state (open, working, to check).
    fn reply_field(&mut self, id: ThreadId, placeholder: String, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentComposer> {
        if let Some((input, _, shown)) = self.replies.get_mut(&id) {
            if *shown != placeholder {
                input.update(cx, |input, cx| input.set_placeholder(placeholder.clone(), window, cx));
                *shown = placeholder;
            }
            return input.clone();
        }
        let agent_name = self
            .review
            .thread(id)
            .and_then(|thread| thread.addressed_to.as_ref())
            .map_or_else(|| SharedString::new_static("the agent"), |agent| SharedString::from(agent.name.clone()));
        let deps = ComposerDeps { cwd: self.doc.read(cx).root.clone(), agent_name };
        let look = SteerBox { lines: 6, scale: 1., framed: false, icon: Some((IconName::Reply, |t| t.text_muted)) };
        let input = cx.new(|cx| {
            let mut composer = AgentComposer::steer_box(deps, look, window, cx);
            composer.set_placeholder(placeholder.clone(), window, cx);
            composer
        });
        let subscription = cx.subscribe_in(&input, window, move |this, _, event: &ComposerEvent, window, cx| {
            if let ComposerEvent::Submit { text, attachments, .. } = event {
                this.send_reply(id, text.clone(), attachments.clone(), window, cx);
            }
        });
        self.replies.insert(id, (input.clone(), subscription, placeholder));
        input
    }

    /// "Send to Worker": a finding goes to the agent whose change it is on.
    fn send_finding(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(path) = self.review.thread(id).map(|thread| thread.anchor.path.clone()) else {
            return;
        };
        let to = self.address(Some(&path), cx);
        if let Err(why) = self.reachable(&to, cx) {
            return self.notice(why, cx);
        }
        match self.edit(cx, |review| review.send_finding(id, to)) {
            Ok(sent) => self.dispatch(sent, true, cx),
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// "Add to review": a finding waits in the review, addressed to the
    /// agent whose change it is on.
    fn add_finding(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(path) = self.review.thread(id).map(|thread| thread.anchor.path.clone()) else {
            return;
        };
        let to = self.address(Some(&path), cx);
        match self.edit(cx, |review| review.add_finding_to_review(id, to)) {
            Ok(_) => self.changed(self.file_of(id), cx),
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    fn dismiss(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        match self.edit(cx, |review| review.dismiss(id)) {
            Ok(_) => self.changed(self.file_of(id), cx),
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// "View edit": the agent's change shows those edits alone; the
    /// review bar offers the whole change again.
    fn view_edits(&mut self, first: usize, last: usize, cx: &mut Context<Self>) {
        self.set.update(cx, |set, cx| set.set_span(Span::Edits { first, last }, cx));
        self.changed(None, cx);
    }

    /// Back from one edit to the whole change and its threads.
    pub fn view_whole(&mut self, cx: &mut Context<Self>) {
        self.set.update(cx, |set, cx| set.set_span(Span::Session, cx));
        self.changed(None, cx);
    }

    /// Open the composer of a kept draft again.
    fn continue_draft(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            if let Some(composer) = &self.composer {
                composer.body.update(cx, |input, cx| input.focus(window, cx));
            }
            return;
        }
        self.close_composer(window, cx);
        if self.edit(cx, |review| review.continue_draft(id)).is_ok() {
            self.current = Some(id);
            self.open_composer(id, window, cx);
            self.changed(self.file_of(id), cx);
            self.show_card(id, cx);
        }
    }

    /// Take a pending comment back out of the review to edit it.
    fn edit_pending(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_composer(window, cx);
        match self.edit(cx, |review| review.remove_from_review(id)) {
            Ok(_) => {
                self.current = Some(id);
                self.open_composer(id, window, cx);
                self.changed(self.file_of(id), cx);
                self.show_card(id, cx);
            }
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Throw a draft or a pending comment away.
    fn discard(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.file_of(id);
        if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            self.composer = None;
            if let Some(surface) = self.surface() {
                surface.update(cx, |surface, cx| {
                    surface.set_commenting(None, cx);
                    surface.focus_handle(cx).focus(window, cx);
                });
            }
        }
        match self.edit(cx, |review| review.discard(id)) {
            Ok(_) => self.changed(file, cx),
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Alt S: add a suggestion to the comment being written, prefilled with
    /// the lines it is on, or go to the one it has.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = &self.composer else {
            return;
        };
        let id = composer.thread;
        if let Some(input) = &composer.suggestion {
            input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        let Some(text) = self.review.thread(id).map(|thread| thread.anchor.text.clone()) else {
            return;
        };
        if self.edit(cx, |review| review.set_suggestion(id, Some(text.clone()))).is_ok() {
            self.open_suggestion(id, text, true, window, cx);
            self.changed(self.file_of(id), cx);
        }
    }

    fn remove_suggestion(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit(cx, |review| review.set_suggestion(id, None)).is_ok() {
            if let Some(composer) = self.composer.as_mut().filter(|composer| composer.thread == id) {
                composer.suggestion = None;
                composer.body.update(cx, |input, cx| input.focus(window, cx));
            }
            self.changed(self.file_of(id), cx);
        }
    }

    /// The text of `id`'s file as it is now, its revision and its file.
    fn current_text(&self, id: ThreadId, cx: &App) -> Result<(FileId, u64, Arc<str>), SharedString> {
        let thread = self.review.thread(id).ok_or(SharedString::new_static("The thread is gone."))?;
        let file = *self.ids.get(&thread.anchor.path).ok_or(SharedString::new_static("The file is no longer part of this change."))?;
        let set = self.set.read(cx);
        let changed = set.file(file).ok_or(SharedString::new_static("The file is no longer part of this change."))?;
        if changed.disk_path().is_none() {
            return Err("This change's new side is not a file on disk, so it can't be edited here.".into());
        }
        let texts = set.texts(file).ok_or(SharedString::new_static("The file is still being read."))?;
        let text = match &texts.new {
            SideText::Text(text) => text.clone(),
            SideText::Absent => Arc::from(""),
            SideText::Unknown | SideText::Binary { .. } => return Err("This file is not text.".into()),
        };
        Ok((file, changed.revision, text))
    }

    /// Whether the suggestion of `id` can be applied (or undone), worked
    /// out once per change to the review.
    fn check(&mut self, id: ThreadId, cx: &App) -> ApplyCheck {
        if let Some(check) = self.checks.get(&id) {
            return check.clone();
        }
        let check = match self.current_text(id, cx) {
            Err(why) => ApplyCheck::Unavailable(why),
            Ok((.., text)) => match self.review.thread(id).map(|thread| thread.state) {
                Some(ThreadState::Applied) => ApplyCheck::Applied(self.review.can_undo_apply(id, &text)),
                _ => match self.review.can_apply(id, &text) {
                    Ok(()) => ApplyCheck::Ready,
                    Err(refused @ (Refused::Outdated(_) | Refused::RangeChanged(_))) => ApplyCheck::Changed(refused),
                    Err(Refused::OldSide(_)) => ApplyCheck::Unavailable("A suggestion on removed lines can't be applied.".into()),
                    Err(refused) => ApplyCheck::Unavailable(refused.to_string().into()),
                },
            },
        };
        self.checks.insert(id, check.clone());
        check
    }

    /// Apply the suggestion the user wrote in `id`: the file is written
    /// through the change set, and the diff shows it as the next edit.
    fn apply(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (file, revision, text) = match self.current_text(id, cx) {
            Ok(found) => found,
            Err(why) => return self.notice(why, cx),
        };
        let before = self.doc.read(cx).state();
        let edit = self.next_edit(cx);
        let applied = match self.edit(cx, |review| review.apply_suggestion(id, &text, edit)) {
            Ok(applied) => applied,
            Err(refused) => return self.notice(refused.to_string(), cx),
        };
        if let Some(steer) = applied.steer.clone() {
            // The comment went out and the agent has not started on it:
            // it is told to drop it, and nothing waits for its answer.
            self.doc.update(cx, |doc, cx| doc.unfollow(id, cx));
            if let Err(why) = self.deliver(steer, false, Vec::new(), cx) {
                self.notice(why, cx);
            }
        }
        if self.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            self.composer = None;
            if let Some(surface) = self.surface() {
                surface.update(cx, |surface, cx| {
                    surface.set_commenting(None, cx);
                    surface.focus_handle(cx).focus(window, cx);
                });
            }
        }
        let path = self.review.thread(id).map(|thread| thread.anchor.path.clone()).unwrap_or_default();
        let new_text: Arc<str> = Arc::from(applied.text.as_str());
        self.doc.update(cx, |doc, cx| doc.set_base(&path, new_text, true, cx));
        self.write(file, revision, applied.text, before, cx);
        self.flash = Some((id, Instant::now()));
        self.changed(Some(file), cx);
    }

    /// Undo the application of `id`'s suggestion. The thread goes back to
    /// where it was: a draft's composer opens again.
    fn undo_apply(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (file, revision, text) = match self.current_text(id, cx) {
            Ok(found) => found,
            Err(why) => return self.notice(why, cx),
        };
        let before = self.doc.read(cx).state();
        let edit = self.next_edit(cx);
        let undone = match self.edit(cx, |review| review.undo_apply(id, &text, edit)) {
            Ok(undone) => undone,
            Err(refused) => return self.notice(refused.to_string(), cx),
        };
        if let Some(resend) = undone.resend.clone() {
            // The agent was told to drop it: it gets the comment again.
            if let Err(why) = self.deliver(resend, true, Vec::new(), cx) {
                self.notice(why, cx);
            }
        }
        let path = self.review.thread(id).map(|thread| thread.anchor.path.clone()).unwrap_or_default();
        self.doc.update(cx, |doc, cx| doc.set_base(&path, Arc::from(undone.text.as_str()), true, cx));
        self.write(file, revision, undone.text, before, cx);
        self.flash = Some((id, Instant::now()));
        self.changed(Some(file), cx);
        if self.review.thread(id).is_some_and(|thread| thread.state == ThreadState::Draft) {
            self.close_composer(window, cx);
            self.current = Some(id);
            self.open_composer(id, window, cx);
            self.changed(Some(file), cx);
            self.show_card(id, cx);
        }
    }

    /// Write `text` over `file` through the change set; when that fails,
    /// the review goes back to `before`.
    fn write(
        &mut self,
        file: FileId,
        revision: u64,
        text: String,
        before: (Arc<Review>, HashMap<String, Arc<str>>),
        cx: &mut Context<Self>,
    ) {
        let write = self.set.update(cx, |set, cx| set.write_text(file, revision, text, cx));
        cx.spawn(async move |this, cx| {
            if let Err(error) = write.await {
                let _ = this.update(cx, |this, cx| {
                    this.doc.update(cx, |doc, cx| doc.restore(before, cx));
                    this.review = this.doc.read(cx).review().clone();
                    let why = match error {
                        crate::changes::WriteError::EditedSince => {
                            "The file changed on disk since it was read; nothing was written.".to_string()
                        }
                        crate::changes::WriteError::Stale => {
                            "The file changed while it was being written; nothing was written.".to_string()
                        }
                        crate::changes::WriteError::Unsupported => "This change can't be written to.".to_string(),
                        crate::changes::WriteError::Failed(message) => message.to_string(),
                    };
                    this.notice(why, cx);
                    this.changed(Some(file), cx);
                });
            }
        })
        .detach();
    }

    /// Resolve the thread, or reopen it when it is closed.
    fn toggle_resolved(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(thread) = self.review.thread(id) else {
            return;
        };
        let result = if matches!(thread.state, ThreadState::Resolved | ThreadState::Dismissed) {
            self.edit(cx, |review| review.reopen(id))
        } else {
            self.edit(cx, |review| review.resolve(id))
        };
        match result {
            Ok(_) => {
                self.opened.remove(&id);
                self.current = Some(id);
                self.changed(self.file_of(id), cx);
            }
            Err(Refused::WrongState { .. }) => {
                self.notice("Only a thread an agent answered, or one whose lines changed under it, can be resolved.", cx)
            }
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Put an outdated thread on the lines its text was found on again.
    fn move_to_match(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(path) = self.review.thread(id).map(|thread| thread.anchor.path.clone()) else {
            return;
        };
        let Some(text) = self.doc.read(cx).base(&path).cloned() else {
            return;
        };
        match self.edit(cx, |review| review.move_to_match(id, &text)) {
            Ok(_) => {
                self.current = Some(id);
                self.changed(self.file_of(id), cx);
                self.jump(id, cx);
            }
            Err(refused) => self.notice(refused.to_string(), cx),
        }
    }

    /// Bring thread `id` on screen: its file opens, a fold over its line
    /// opens just enough, the line and the card (even one under another
    /// card on the same line) scroll into view, and the card flashes.
    pub fn jump(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(thread) = self.review.thread(id) else {
            return;
        };
        self.current = Some(id);
        let Some(&file) = self.ids.get(&thread.anchor.path) else {
            self.notice(format!("{} is no longer part of this change.", thread.anchor.path), cx);
            cx.notify();
            return;
        };
        let (side, line) = (to_diff_side(thread.anchor.side), marker_line(&thread.anchor.range));
        self.flash = Some((id, Instant::now()));
        if let Some(surface) = self.surface() {
            surface.update(cx, |surface, cx| surface.reveal_host_row(file, side, line, id.0, cx));
        }
        cx.notify();
    }

    /// Go to the first thread of `path`.
    pub fn jump_first_in(&mut self, path: &str, cx: &mut Context<Self>) {
        let first = self.in_order(cx).into_iter().find(|id| self.review.thread(*id).is_some_and(|thread| thread.anchor.path == path));
        if let Some(first) = first {
            self.jump(first, cx);
        }
    }

    /// The threads in the order F7 goes through them: by the files' order
    /// in the change, then by line.
    fn in_order(&self, cx: &App) -> Vec<ThreadId> {
        let places: HashMap<FileId, usize> = self.set.read(cx).files().iter().enumerate().map(|(place, file)| (file.id, place)).collect();
        let mut threads: Vec<(usize, usize, ThreadId)> = self
            .review
            .threads()
            .iter()
            .filter_map(|thread| {
                let place = places.get(self.ids.get(&thread.anchor.path)?)?;
                Some((*place, marker_line(&thread.anchor.range), thread.id))
            })
            .collect();
        threads.sort_unstable();
        threads.into_iter().map(|(.., id)| id).collect()
    }

    /// F7 and Shift F7.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let order = self.in_order(cx);
        if order.is_empty() {
            return;
        }
        let at = self.current.and_then(|current| order.iter().position(|id| *id == current));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => order.len() - 1,
            (Some(at), true) => (at + 1) % order.len(),
            (Some(at), false) => (at + order.len() - 1) % order.len(),
        };
        self.jump(order[next], cx);
    }

    /// The thread the keys act on: the one being written, else the current
    /// one.
    fn here(&self) -> Option<ThreadId> {
        self.composer.as_ref().map(|composer| composer.thread).or(self.current).filter(|id| self.review.thread(*id).is_some())
    }

    /// Alt R.
    pub fn toggle_resolved_here(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.here() {
            self.toggle_resolved(id, cx);
        }
    }

    /// Ctrl Alt Enter.
    pub fn apply_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.here() else {
            return;
        };
        if self.review.thread(id).is_some_and(|thread| thread.state == ThreadState::Applied) {
            self.undo_apply(id, window, cx);
        } else {
            self.apply(id, window, cx);
        }
    }

    /// R: edit the pending comment, go on with the draft, or write in the
    /// thread the agent has.
    pub fn edit_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.here() else {
            return;
        };
        match self.review.thread(id).map(|thread| (thread.state, card::reply_placeholder(thread))) {
            Some((ThreadState::Pending, _)) => self.edit_pending(id, window, cx),
            Some((ThreadState::Draft, _)) => self.continue_draft(id, window, cx),
            Some((ThreadState::Open | ThreadState::Working | ThreadState::ToCheck, placeholder)) => {
                let input = self.reply_field(id, placeholder, window, cx);
                self.jump(id, cx);
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            _ => {}
        }
    }

    /// Ctrl Shift Enter.
    pub fn send_review_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_review(false, window, cx);
    }

    pub fn suggest_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.suggest(window, cx);
    }

    pub fn close_composer_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_composer(window, cx);
    }

    /// The review's keys on `host`, the element around the diff `this` is
    /// drawn on: every view of a review answers them the same way. `C` is
    /// the host's ([`CommentHere`]): a pull request's view takes it too.
    pub fn keys<E: InteractiveElement>(this: &Entity<Self>, host: E) -> E {
        fn run<A: 'static>(
            this: &Entity<ReviewThreads>,
            act: fn(&mut ReviewThreads, &mut Window, &mut Context<ReviewThreads>),
        ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
            let this = this.clone();
            move |_, window, cx| this.update(cx, |this, cx| act(this, window, cx))
        }
        let keeps = this.clone();
        host.key_context(REVIEW_CONTEXT)
            // Ctrl Y keeps through the review, which asks first when
            // comments were never sent or answers never checked.
            .capture_action(move |_: &KeepEverything, window, cx| {
                if keeps.read(cx).set.read(cx).actions() == Actions::KeepUndo {
                    cx.stop_propagation();
                    keeps.update(cx, |review, cx| review.keep(window, cx));
                }
            })
            .on_action(run::<NextThread>(this, |this, _, cx| this.step(true, cx)))
            .on_action(run::<PreviousThread>(this, |this, _, cx| this.step(false, cx)))
            .on_action(run::<ToggleResolved>(this, |this, _, cx| this.toggle_resolved_here(cx)))
            .on_action(run::<ApplySuggestion>(this, Self::apply_here))
            .on_action(run::<EditThread>(this, Self::edit_here))
            .on_action(run::<Suggest>(this, Self::suggest_here))
            .on_action(run::<CloseComposer>(this, Self::close_composer_here))
            .on_action(run::<SendReview>(this, Self::send_review_here))
    }

    /// The Threads list's filter.
    pub fn set_filter(&mut self, filter: ThreadFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    /// The lane beside one line.
    fn lane(&mut self, cell: LaneCell, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let look = self.lanes.get(&(cell.file, cell.side)).map(|lane| lane.look(cell.line)).unwrap_or_default();
        if look.marker.is_none() && look.bar.is_none() && !cell.hovered {
            return None;
        }
        let t = crate::theme::tokens(cx);
        let mut lane = div().relative().size_full();
        if let Some((marker, starts, ends)) = look.bar {
            let (_, color) = lanes::marker_face(marker, &t);
            lane = lane.child(
                div()
                    .absolute()
                    .left(px(23.))
                    .top(px(if starts { 3. } else { 0. }))
                    .bottom(px(if ends { 3. } else { 0. }))
                    .w(px(2.))
                    .rounded(px(1.))
                    .bg(color),
            );
        }
        if let Some((thread, marker)) = look.marker {
            let (icon, color) = lanes::marker_face(marker, &t);
            let fade = motion::duration(MARKER_FADE, cx);
            let shown = self
                .born
                .get(&thread)
                .map_or(1., |(_, born)| if fade.is_zero() { 1. } else { (born.elapsed().as_secs_f32() / fade.as_secs_f32()).min(1.) });
            if shown < 1. {
                window.request_animation_frame();
            }
            // An agent at work: a disc breathes behind the marker (a loop,
            // so not at Fast or with reduced motion).
            let breathe = motion::duration(BREATH, cx);
            if marker == Marker::Working && !breathe.is_zero() && motion::pace(cx) != motion::Pace::Fast {
                lane = lane.child(
                    div().absolute().left(px(3.)).top(px(0.5)).size(px(20.)).rounded_full().bg(t.accent.opacity(0.16)).with_animation(
                        ("review-breathe", thread.0),
                        Animation::new(breathe).repeat(),
                        |disc, phase| disc.opacity(0.25 + 0.75 * (0.5 - 0.5 * (phase * std::f32::consts::TAU).cos())),
                    ),
                );
            }
            lane = lane.child(
                div()
                    .absolute()
                    .left(px(6.))
                    .top(px(3.5))
                    .opacity(shown)
                    .child(gpui_kit::component::Icon::new(icon).size(px(14.)).text_color(color)),
            );
        } else if cell.hovered {
            // The add button, fading and growing in.
            let since = match self.hover {
                Some((file, side, line, since)) if (file, side, line) == (cell.file, cell.side, cell.line) => since,
                _ => {
                    let now = Instant::now();
                    self.hover = Some((cell.file, cell.side, cell.line, now));
                    now
                }
            };
            let fade = motion::duration(HOVER_FADE, cx);
            let shown = if fade.is_zero() { 1. } else { (since.elapsed().as_secs_f32() / fade.as_secs_f32()).min(1.) };
            if shown < 1. {
                window.request_animation_frame();
            }
            let size = 18. * (0.9 + 0.1 * shown);
            lane = lane.child(
                div()
                    .absolute()
                    .left(px((26. - size) / 2.))
                    .top(px((21. - size) / 2.))
                    .size(px(size))
                    .rounded(px(6.))
                    .bg(t.primary)
                    .opacity(shown)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Plus).size(px(12.)).text_color(t.on_primary)),
            );
        }
        Some(lane.into_any_element())
    }

    /// What a fold row says about the threads on the lines it hides.
    fn fold(&mut self, file: FileId, lines: Range<usize>, _: &mut Window, cx: &mut Context<Self>) -> Option<(SharedString, AnyElement)> {
        let (count, first) = self.lanes.get(&(file, Side::New)).map(|lane| lane.within(&lines))?;
        let (thread, marker) = first?;
        let t = crate::theme::tokens(cx);
        let (icon, color) = lanes::marker_face(marker, &t);
        let label: SharedString = if count == 1 { "1 thread".into() } else { format!("{count} threads").into() };
        let mark = div()
            .id(("review-fold-mark", thread.0))
            .size(px(18.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .hover(|style| style.bg(t.text.opacity(0.08)))
            .child(gpui_kit::component::Icon::new(icon).size(px(14.)).text_color(color))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new("Show the thread").build(window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.jump(thread, cx);
            }));
        Some((label, mark.into_any_element()))
    }

    /// The comment badge on a file's header.
    fn badge(&mut self, file: FileId, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.paths.get(&file)?.clone();
        let (count, to_check) = self.count_on(&path);
        if count == 0 {
            return None;
        }
        Some(
            card::badge(("review-header-badge", file_key(file)), count, to_check, &crate::theme::tokens(cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.jump_first_in(&path, cx);
                }))
                .into_any_element(),
        )
    }
}

/// A number for a file's elements.
fn file_key(file: FileId) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut hasher);
    hasher.finish()
}
