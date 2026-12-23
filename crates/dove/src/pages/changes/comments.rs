//! Inline review comments in the Changes view: commenting on diff lines,
//! inline composer and thread cards, applying suggestions, and the review bar
//! pinned under the diff.
//!
//! Backed by `dove-review`'s model and the shared [`ReviewDoc`]
//! (`panes::review::doc`), so comments persist beside the repository or
//! session, remap their anchors as files change, and deliver structured
//! reviews to agents with answers read back into each thread.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use dove_diff::{Row, RowKind, Side as DiffSide, SideRow};
use dove_review::{
    Agent, Anchor, Author, Comment, Refused, Sent, Side as ReviewSide, Thread, ThreadId, ThreadState, Timestamp, line_label,
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{InputEvent, Textarea, TextareaState},
    tooltip::{ManagedTooltipExt as _, Tooltip},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ChangesPage, diff::SectionKind, hunks::FileDiff};
use crate::{
    agents::{AgentSession, AgentStore},
    chrome::confirm::Confirm,
    kit::{Btn, Control as _, icon_or_spinner},
    panes::review::{self, DocEvent, ReviewDoc, Store},
    project::NoticeLevel,
    theme::{Tokens, tokens, with_alpha},
    workspace::notify,
};

/// How often the review bar's elapsed timer redraws while an agent is
/// answering.
const CLOCK_TICK: Duration = Duration::from_secs(1);

/// Which change a [`ReviewDoc`] belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum DocKey {
    Agent(EntityId),
    WorkingTree(PathBuf),
}

/// An inline comment composer open in the diff.
pub(super) struct CommentComposer {
    pub thread: ThreadId,
    pub body: Entity<TextareaState>,
    pub suggestion: Option<Entity<TextareaState>>,
    _subscriptions: Vec<Subscription>,
}

/// Per-page state for inline review comments.
#[derive(Default)]
pub(super) struct CommentsState {
    pub doc: Option<Entity<ReviewDoc>>,
    doc_key: Option<DocKey>,
    _doc_sub: Option<Subscription>,
    pub composer: Option<CommentComposer>,
    replies: HashMap<ThreadId, (Entity<TextareaState>, Subscription, String)>,
    pub expanded: HashSet<ThreadId>,
    clock: Option<Task<()>>,
    /// Whether the active review doc had active agent flights on the last
    /// check, so finishing a flight refreshes git diffs immediately.
    had_flights: bool,
    /// Last seen `to_check` count so mid-flight answers refresh the diff too.
    last_to_check: usize,
}

impl CommentsState {
    /// Whether any comment composer or reply input has keyboard focus.
    pub fn input_focused(&self, window: &Window, cx: &App) -> bool {
        if let Some(composer) = &self.composer {
            if composer.body.read(cx).focus_handle(cx).is_focused(window) {
                return true;
            }
            if let Some(suggestion) = &composer.suggestion
                && suggestion.read(cx).focus_handle(cx).is_focused(window)
            {
                return true;
            }
        }
        self.replies.values().any(|(input, _, _)| input.read(cx).focus_handle(cx).is_focused(window))
    }
}

/// Build an [`Anchor`] covering unified diff rows `rows` of `diff`.
///
/// If every row in `rows` is a removed line, anchors on [`ReviewSide::Old`]
/// using the old line numbers; otherwise anchors on [`ReviewSide::New`] using
/// the added and context lines in `rows`.
pub(super) fn anchor_for_rows(diff: &FileDiff, rows: Range<usize>, path: &str, edit: u32) -> Option<Anchor> {
    if rows.is_empty() {
        return None;
    }
    let total = diff.diff.rows().len();
    let end = rows.end.min(total);
    if rows.start >= end {
        return None;
    }
    let mut old_range: Option<Range<usize>> = None;
    let mut new_range: Option<Range<usize>> = None;
    let grow = |slot: &mut Option<Range<usize>>, line: usize| {
        *slot = Some(match slot.take() {
            Some(existing) => existing.start.min(line)..existing.end.max(line + 1),
            None => line..line + 1,
        });
    };
    for row in rows.start..end {
        let at = diff.diff.row(row);
        match at.kind {
            RowKind::Removed => {
                if let Some(line) = at.old {
                    grow(&mut old_range, line);
                }
            }
            RowKind::Added | RowKind::Context => {
                if let Some(line) = at.new {
                    grow(&mut new_range, line);
                }
            }
        }
    }
    if let Some(range) = new_range {
        Some(Anchor::capture(path, ReviewSide::New, range, &diff.new, edit))
    } else {
        old_range.map(|range| Anchor::capture(path, ReviewSide::Old, range, &diff.old, edit))
    }
}

/// Build an [`Anchor`] for a single side-by-side row on `side`.
pub(super) fn anchor_for_side_row(diff: &FileDiff, side: DiffSide, row: usize, path: &str, edit: u32) -> Option<Anchor> {
    if row >= diff.diff.side_rows().len() {
        return None;
    }
    let at = diff.diff.side_row(row);
    match side {
        DiffSide::Old => {
            let line = at.old?;
            Some(Anchor::capture(path, ReviewSide::Old, line..line + 1, &diff.old, edit))
        }
        DiffSide::New => {
            let line = at.new?;
            Some(Anchor::capture(path, ReviewSide::New, line..line + 1, &diff.new, edit))
        }
    }
}

/// Whether unified row `at` lies inside `anchor.range` on `anchor.side`.
pub(super) fn row_matches_anchor(at: &Row, anchor: &Anchor) -> bool {
    match anchor.side {
        ReviewSide::Old => at.kind == RowKind::Removed && at.old.is_some_and(|line| anchor.range.contains(&line)),
        ReviewSide::New => at.kind != RowKind::Removed && at.new.is_some_and(|line| anchor.range.contains(&line)),
    }
}

/// Whether unified row `at` is the last line of `anchor.range` (where the
/// thread card sits directly underneath).
pub(super) fn row_ends_anchor(at: &Row, anchor: &Anchor) -> bool {
    let Some(last) = anchor.range.end.checked_sub(1) else {
        return false;
    };
    match anchor.side {
        ReviewSide::Old => at.kind == RowKind::Removed && at.old == Some(last),
        ReviewSide::New => at.kind != RowKind::Removed && at.new == Some(last),
    }
}

/// Whether split row `at` lies inside `anchor.range`.
pub(super) fn side_row_matches_anchor(at: &SideRow, anchor: &Anchor) -> bool {
    match anchor.side {
        ReviewSide::Old => at.old.is_some_and(|line| anchor.range.contains(&line)),
        ReviewSide::New => at.new.is_some_and(|line| anchor.range.contains(&line)),
    }
}

/// Whether split row `at` is the last line of `anchor.range`.
pub(super) fn side_row_ends_anchor(at: &SideRow, anchor: &Anchor) -> bool {
    let Some(last) = anchor.range.end.checked_sub(1) else {
        return false;
    };
    match anchor.side {
        ReviewSide::Old => at.old == Some(last),
        ReviewSide::New => at.new == Some(last),
    }
}

/// Estimated vertical height of an inline thread card, for scroll viewport
/// culling (`Sight`).
pub(super) fn estimate_thread_height(thread: &Thread, composing: bool, expanded: bool) -> f32 {
    if composing {
        let suggestion = thread.own_suggestion().map_or(0., |s| 40. + 20. * s.lines().len().max(1) as f32);
        return 140. + suggestion;
    }
    let one_line = match thread.state {
        ThreadState::Draft => true,
        state => state.is_closed() && !expanded,
    };
    if one_line {
        return 38.;
    }
    let comments = thread.comments.len() as f32 * 56.;
    let suggestion = thread.own_suggestion().map_or(0., |s| 40. + 20. * s.lines().len().max(1) as f32);
    let outdated = if thread.outdated.is_some() && !thread.state.is_closed() { 34. } else { 0. };
    let reply = if matches!(thread.state, ThreadState::Open | ThreadState::Working | ThreadState::ToCheck) { 44. } else { 0. };
    46. + comments + suggestion + outdated + reply
}

/// Accent colour for a thread's gutter range marker.
pub(super) fn thread_marker_color(thread: &Thread, t: &Tokens) -> Hsla {
    if thread.outdated.is_some() && !thread.state.is_closed() {
        return t.text_muted;
    }
    match thread.state {
        ThreadState::Draft | ThreadState::Pending | ThreadState::Open | ThreadState::Working => t.blue,
        ThreadState::ToCheck | ThreadState::Finding => t.yellow,
        ThreadState::Resolved | ThreadState::Applied => t.green,
        ThreadState::Dismissed => t.text_muted,
    }
}

/// "1 comment", "2 comments".
pub(super) fn format_comments(count: usize) -> String {
    if count == 1 { "1 comment".to_string() } else { format!("{count} comments") }
}

/// Open/active comment count and whether any thread is `ToCheck` for `display`
/// in an already-live review document (used for file-list badges).
pub(super) fn file_badge_counts(
    session: Option<&Entity<AgentSession>>,
    root: Option<&std::path::Path>,
    display: &str,
    cx: &mut App,
) -> (usize, bool) {
    let store = match session {
        Some(session) => Some(review::agent_store(session, &crate::changes::Who::Everyone, cx)),
        None => root.and_then(|root| Store::beside_repository(root, "working_tree")),
    };
    let Some(store) = store else {
        return (0, false);
    };
    // Check live doc only so rendering the file list never blocks on disk I/O.
    let Some(doc) = ReviewDoc::live(&store, cx) else {
        return (0, false);
    };
    let mut active = 0usize;
    let mut to_check = false;
    for thread in doc.read(cx).review().threads() {
        if thread.anchor.path == display && !thread.state.is_closed() {
            active += 1;
            if matches!(thread.state, ThreadState::ToCheck | ThreadState::Finding) {
                to_check = true;
            }
        }
    }
    (active, to_check)
}

impl ChangesPage {
    /// Ensure `self.comments.doc` points at the [`ReviewDoc`] for the currently
    /// shown diff's primary section (agent session or working tree).
    pub(super) fn sync_review_doc(&mut self, cx: &mut Context<Self>) {
        let Some(section) = self.diff.sections.first() else {
            return;
        };
        if section.kind == SectionKind::View {
            if self.comments.doc.is_some() {
                self.close_comment_composer(cx);
                self.comments.doc = None;
                self.comments.doc_key = None;
                self.comments._doc_sub = None;
                self.comments.replies.clear();
                self.comments.clock = None;
            }
            return;
        }
        let agent = section.set.read(cx).agent_session().map(|(session, who)| (session.clone(), who.clone()));
        let target = if let Some((session, who)) = agent {
            let key = DocKey::Agent(session.entity_id());
            let store = review::agent_store(&session, &who, cx);
            let root = session.read(cx).cwd().to_path_buf();
            Some((key, Some(store), Some(session), root))
        } else {
            self.root.clone().map(|root| {
                let key = DocKey::WorkingTree(root.clone());
                let store = Store::beside_repository(&root, "working_tree");
                (key, store, None, root)
            })
        };
        let Some((key, store, session, root)) = target else {
            return;
        };
        if self.comments.doc_key.as_ref() == Some(&key) && self.comments.doc.is_some() {
            self.ensure_comment_clock(cx);
            return;
        }
        self.close_comment_composer(cx);
        self.comments.replies.clear();
        self.comments.expanded.clear();
        let doc = ReviewDoc::open(store, session, root, cx);
        let sub = cx.subscribe(&doc, |this, doc, event: &DocEvent, cx| match event {
            DocEvent::Loaded => {
                this.rebase_comments(cx);
                this.ensure_comment_clock(cx);
                cx.notify();
            }
            DocEvent::Changed => {
                let doc_read = doc.read(cx);
                let has_flights = doc_read.has_flights();
                let to_check = doc_read.review().counts().to_check;
                let should_refresh = (this.comments.had_flights && !has_flights) || to_check > this.comments.last_to_check;
                this.comments.had_flights = has_flights;
                this.comments.last_to_check = to_check;
                if should_refresh {
                    this.refresh_diff_after_comment_edit(cx);
                }
                this.ensure_comment_clock(cx);
                cx.notify();
            }
            DocEvent::Notice(message) => {
                log::warn!("review notice: {message}");
                cx.notify();
            }
        });
        self.comments.had_flights = doc.read(cx).has_flights();
        self.comments.last_to_check = doc.read(cx).review().counts().to_check;
        self.comments.doc = Some(doc);
        self.comments.doc_key = Some(key);
        self.comments._doc_sub = Some(sub);
        self.ensure_comment_clock(cx);
    }

    /// Rebase the active [`ReviewDoc`]'s anchors onto the currently loaded
    /// section's new text.
    pub(super) fn rebase_comments(&mut self, cx: &mut Context<Self>) {
        self.sync_review_doc(cx);
        let (Some(doc), Some(section)) = (self.comments.doc.clone(), self.diff.sections.first()) else {
            return;
        };
        if section.kind == SectionKind::View {
            return;
        }
        let path = section.display.to_string();
        let new_text = section.diff.new.clone();
        let edit = self.comment_edit_count(cx);
        doc.update(cx, |doc, cx| {
            doc.rebase(&path, new_text, edit, cx);
        });
    }

    /// Keep a 1-second timer running while an agent has review threads in
    /// flight so the elapsed clock stays live.
    fn ensure_comment_clock(&mut self, cx: &mut Context<Self>) {
        let running = self.comments.doc.as_ref().is_some_and(|doc| {
            let doc = doc.read(cx);
            doc.has_flights() || doc.review().threads().iter().any(|thread| thread.state == ThreadState::Working)
        });
        if running && self.comments.clock.is_none() {
            self.comments.clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(CLOCK_TICK).await;
                    let keep = this
                        .update(cx, |this, cx| {
                            let still = this.comments.doc.as_ref().is_some_and(|doc| {
                                let doc = doc.read(cx);
                                doc.has_flights() || doc.review().threads().iter().any(|thread| thread.state == ThreadState::Working)
                            });
                            if still {
                                for set in [&this.working, &this.staged].into_iter().flatten() {
                                    set.update(cx, |set, cx| set.refresh(cx));
                                }
                            } else {
                                this.comments.clock = None;
                            }
                            cx.notify();
                            still
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }));
        } else if !running {
            self.comments.clock = None;
        }
    }

    /// Edit number for new anchors / remapping.
    fn comment_edit_count(&self, cx: &App) -> u32 {
        let threads = self
            .comments
            .doc
            .as_ref()
            .map(|doc| {
                doc.read(cx)
                    .review()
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
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        let agent = self
            .diff
            .sections
            .first()
            .and_then(|section| section.set.read(cx).range())
            .map_or(0, |range| u32::try_from(range.last).unwrap_or(u32::MAX));
        threads.max(agent)
    }

    /// Default recipient for a comment on `section_ix`.
    fn comment_recipient(&self, section_ix: usize, cx: &App) -> Agent {
        if let Some(section) = self.diff.sections.get(section_ix)
            && let Some((session, who)) = section.set.read(cx).agent_session()
        {
            let lead = session.read(cx).info().name.to_string();
            let edited_by = section.set.read(cx).file(section.file).map(|file| file.agents.as_slice()).unwrap_or_default();
            let name = review::author_of(who, edited_by, &lead);
            return Agent::new(review::agent_id(session, name, cx), name);
        }
        Agent::new(review::NEW_SESSION, dove_agents::native::NAME)
    }

    /// All candidate recipients for a thread on the current diff.
    fn comment_recipients(&self, cx: &App) -> Vec<Agent> {
        let mut agents = Vec::new();
        if let Some(section) = self.diff.sections.first()
            && let Some((session, _)) = section.set.read(cx).agent_session()
        {
            let author = self.comment_recipient(0, cx);
            let lead_name = session.read(cx).info().name.to_string();
            let lead = Agent::new(review::agent_id(session, &lead_name, cx), lead_name);
            if lead.id != author.id {
                agents.push(author);
            }
            agents.push(lead);
        }
        if AgentStore::read_global(cx).startable().is_some() {
            let fresh = Agent::new(review::NEW_SESSION, dove_agents::native::NAME);
            if !agents.iter().any(|agent| agent.id == fresh.id) {
                agents.push(fresh);
            }
        }
        agents
    }

    /// Cycle the recipient of draft/pending thread `id`.
    fn cycle_comment_recipient(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let candidates = self.comment_recipients(cx);
        if candidates.len() <= 1 {
            return;
        }
        let Some(doc) = self.comments.doc.clone() else { return };
        let current = doc.read(cx).review().thread(id).and_then(|thread| thread.addressed_to.clone());
        let next_ix =
            current.as_ref().and_then(|cur| candidates.iter().position(|c| c.id == cur.id)).map_or(0, |ix| (ix + 1) % candidates.len());
        let next = candidates[next_ix].clone();
        let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.address_to(id, next)));
        cx.notify();
    }

    /// Threads on `display` (the shown file's relative path), in anchor order.
    pub(super) fn threads_for_file(&self, display: &str, cx: &App) -> Vec<Thread> {
        let Some(doc) = &self.comments.doc else {
            return Vec::new();
        };
        let mut threads: Vec<Thread> =
            doc.read(cx).review().threads().iter().filter(|thread| thread.anchor.path == display).cloned().collect();
        threads.sort_by_key(|thread| (thread.anchor.range.start, thread.id.0));
        threads
    }

    /// Start a new inline comment anchored to unified rows `rows` in `section_ix`.
    pub(super) fn comment_on_rows(&mut self, section_ix: usize, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_review_doc(cx);
        let Some(section) = self.diff.sections.get(section_ix) else { return };
        if section.kind == SectionKind::View {
            return;
        }
        let display = section.display.to_string();
        let new_text = section.diff.new.clone();
        let edit = self.comment_edit_count(cx);
        let Some(anchor) = anchor_for_rows(&section.diff, rows, &display, edit) else { return };
        let to = self.comment_recipient(section_ix, cx);
        self.start_comment_draft(anchor, to, new_text, window, cx);
    }

    /// Start a new inline comment anchored to split row `row` on `side` in
    /// `section_ix`.
    pub(super) fn comment_on_side_row(
        &mut self,
        section_ix: usize,
        side: DiffSide,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_review_doc(cx);
        let Some(section) = self.diff.sections.get(section_ix) else { return };
        if section.kind == SectionKind::View {
            return;
        }
        let display = section.display.to_string();
        let new_text = section.diff.new.clone();
        let edit = self.comment_edit_count(cx);
        let Some(anchor) = anchor_for_side_row(&section.diff, side, row, &display, edit) else { return };
        let to = self.comment_recipient(section_ix, cx);
        self.start_comment_draft(anchor, to, new_text, window, cx);
    }

    /// Keyboard shortcut `C`: comment on picked lines, else the hovered line.
    pub(super) fn comment_here(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(picked) = self.diff.picked {
            self.comment_on_rows(picked.section, picked.rows(), window, cx);
            return true;
        }
        if let Some((section, row)) = self.diff.hovered {
            self.comment_on_rows(section, row..row + 1, window, cx);
            return true;
        }
        false
    }

    fn start_comment_draft(&mut self, anchor: Anchor, to: Agent, new_text: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        self.close_comment_composer(cx);
        self.diff.picked = None;
        let path = anchor.path.clone();
        let started = doc.update(cx, |doc, cx| {
            let id = doc.edit(cx, |review| {
                let id = review.next_id();
                review.start_draft(id, anchor, to, review::now()).map(|_| id)
            });
            if id.is_ok() {
                doc.set_base(&path, new_text, false, cx);
            }
            id
        });
        match started {
            Ok(id) => {
                self.open_comment_composer(id, window, cx);
                cx.notify();
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Open the inline composer for draft thread `id`.
    fn open_comment_composer(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let Some(thread) = doc.read(cx).review().thread(id).cloned() else { return };
        let body_text = thread.comments.last().map(|comment| comment.body.clone()).unwrap_or_default();
        let suggestion_text = thread.own_suggestion().map(|suggestion| suggestion.text.clone());
        let name = thread.addressed_to.as_ref().map_or_else(|| "the agent".to_string(), |agent| agent.name.clone());
        let body = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true).placeholder(format!("Tell {name} what to change\u{2026}"))
        });
        body.update(cx, |input, cx| input.set_value(body_text, window, cx));
        let sub = cx.subscribe_in(&body, window, move |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let value = input.read(cx).value().to_string();
                if let Some(doc) = this.comments.doc.clone() {
                    let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.edit_body(id, value)));
                    cx.notify();
                }
            }
            InputEvent::PressEnter { secondary: false, shift: false } => this.add_comment_to_review(id, window, cx),
            InputEvent::PressEnter { secondary: true, .. } => this.send_comment_now(id, window, cx),
            _ => {}
        });
        self.comments.composer = Some(CommentComposer { thread: id, body: body.clone(), suggestion: None, _subscriptions: vec![sub] });
        if let Some(text) = suggestion_text {
            self.open_comment_suggestion(id, text, false, window, cx);
        }
        body.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Open or focus the code-suggestion editor inside the active composer.
    fn open_comment_suggestion(&mut self, id: ThreadId, text: String, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 16));
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        let sub = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(doc) = this.comments.doc.clone()
            {
                let value = input.read(cx).value().to_string();
                let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.set_suggestion(id, Some(value))));
                cx.notify();
            }
        });
        if let Some(composer) = self.comments.composer.as_mut().filter(|composer| composer.thread == id) {
            composer.suggestion = Some(input.clone());
            composer._subscriptions.push(sub);
        }
        if focus {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Toggle a suggested code replacement for the draft in the composer.
    fn toggle_comment_suggestion(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        if self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id && composer.suggestion.is_some()) {
            if let Some(composer) = self.comments.composer.as_mut() {
                composer.suggestion = None;
            }
            let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.set_suggestion(id, None)));
            cx.notify();
            return;
        }
        let Some(thread) = doc.read(cx).review().thread(id).cloned() else { return };
        let seed = thread.anchor.lines().join("\n");
        let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.set_suggestion(id, Some(seed.clone()))));
        self.open_comment_suggestion(id, seed, true, window, cx);
        cx.notify();
    }

    /// Close the open composer: keep a non-empty draft as one line, discard an
    /// empty one.
    pub(super) fn close_comment_composer(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(composer) = self.comments.composer.take() else {
            return false;
        };
        let id = composer.thread;
        if let Some(doc) = self.comments.doc.clone() {
            let empty = doc.read(cx).review().thread(id).is_some_and(|thread| {
                thread.state == ThreadState::Draft
                    && thread.comments.last().is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none())
            });
            let is_draft = doc.read(cx).review().thread(id).is_some_and(|thread| thread.state == ThreadState::Draft);
            if is_draft {
                doc.update(cx, |doc, cx| {
                    let _ = doc.edit(cx, |review| if empty { review.discard(id).map(|_| ()) } else { review.keep_draft(id).map(|_| ()) });
                });
            }
        }
        cx.notify();
        true
    }

    /// Add the draft being composed to the pending review (`Enter`).
    fn add_comment_to_review(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let result = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.add_to_review(id)));
        match result {
            Ok(_) => {
                if self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id) {
                    self.comments.composer = None;
                }
                self.focus_handle.focus(window, cx);
                cx.notify();
            }
            Err(Refused::EmptyComment(_)) => {}
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Send one comment immediately (`Cmd/Ctrl+Enter` or "Send now").
    fn send_comment_now(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let Some(to) = doc.read(cx).review().thread(id).and_then(|thread| thread.addressed_to.clone()) else { return };
        if let Err(why) = doc.read(cx).reachable(&to, cx) {
            notify(window, cx, NoticeLevel::Error, why);
            return;
        }
        let result = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.send_now(id)));
        match result {
            Ok(sent) => {
                if self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id) {
                    self.comments.composer = None;
                }
                self.deliver_comment_sent(doc, sent, true, window, cx);
                self.focus_handle.focus(window, cx);
            }
            Err(Refused::EmptyComment(_)) => {}
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Send every pending comment in this review as one message per agent
    /// (`Cmd/Ctrl+Shift+Enter` or "Send N to …").
    pub(super) fn send_comment_review(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let agents = doc.read(cx).review().pending_by_agent();
        if agents.is_empty() {
            return;
        }
        if let Some(why) = agents.iter().find_map(|(agent, _)| doc.read(cx).reachable(agent, cx).err()) {
            notify(window, cx, NoticeLevel::Error, why);
            return;
        }
        let result = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.send_review(confirmed)));
        match result {
            Ok(sent) => self.deliver_comment_sent(doc, sent, true, window, cx),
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
                            let _ = this.update_in(cx, |this, window, cx| this.send_comment_review(true, window, cx));
                        }
                    })
                    .detach();
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    fn deliver_comment_sent(&mut self, doc: Entity<ReviewDoc>, sent: Sent, follow: bool, window: &mut Window, cx: &mut Context<Self>) {
        for message in sent.messages {
            let outcome = doc.update(cx, |doc, cx| doc.deliver(message, follow, Vec::new(), cx));
            if let Err(why) = outcome {
                notify(window, cx, NoticeLevel::Error, why);
            }
        }
        self.ensure_comment_clock(cx);
        self.comments.had_flights = doc.read(cx).has_flights();
        cx.notify();
    }

    /// Refresh git change sets and project status after an answering agent or
    /// applied suggestion modifies files on disk.
    fn refresh_diff_after_comment_edit(&mut self, cx: &mut Context<Self>) {
        for set in [&self.working, &self.staged].into_iter().flatten() {
            set.update(cx, |set, cx| set.refresh(cx));
        }
        self.deps.project.update(cx, |project, cx| project.refresh_git(cx));
        self.diff.stale = true;
    }

    /// Continue a kept draft or re-edit a pending comment.
    fn edit_comment(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let state = doc.read(cx).review().thread(id).map(|thread| thread.state);
        self.close_comment_composer(cx);
        let ok = match state {
            Some(ThreadState::Draft) => doc.update(cx, |doc, cx| doc.edit(cx, |review| review.continue_draft(id))).is_ok(),
            Some(ThreadState::Pending) => doc.update(cx, |doc, cx| doc.edit(cx, |review| review.remove_from_review(id))).is_ok(),
            _ => false,
        };
        if ok {
            self.open_comment_composer(id, window, cx);
            cx.notify();
        }
    }

    /// Discard a draft or remove a pending comment.
    fn discard_comment(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        if self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id) {
            self.comments.composer = None;
        }
        let state = doc.read(cx).review().thread(id).map(|thread| thread.state);
        let result = doc.update(cx, |doc, cx| {
            doc.edit(cx, |review| {
                if state == Some(ThreadState::Pending) {
                    let _ = review.remove_from_review(id);
                }
                review.discard(id)
            })
        });
        if let Err(refused) = result {
            notify(window, cx, NoticeLevel::Error, refused.to_string());
        }
        cx.notify();
    }

    /// Send an in-thread reply to an open, working, or to-check thread.
    fn send_comment_reply(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let Some((input, ..)) = self.comments.replies.get(&id) else { return };
        let input = input.clone();
        let text = input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(to) = doc.read(cx).review().thread(id).and_then(|thread| thread.addressed_to.clone()) else { return };
        if let Err(why) = doc.read(cx).reachable(&to, cx) {
            notify(window, cx, NoticeLevel::Error, why);
            return;
        }
        let awaited = doc.read(cx).has_flight_for(id);
        let result = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.reply(id, text, review::now())));
        match result {
            Ok(sent) => {
                input.update(cx, |input, cx| input.set_value("", window, cx));
                self.deliver_comment_sent(doc, sent, !awaited, window, cx);
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Resolve an open/to-check/outdated thread, or reopen a resolved one.
    fn toggle_comment_resolved(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        let resolved = doc.read(cx).review().thread(id).is_some_and(|thread| thread.state == ThreadState::Resolved);
        let result = doc.update(cx, |doc, cx| {
            let outcome = doc.edit(cx, |review| if resolved { review.reopen(id) } else { review.resolve(id) });
            if !resolved && outcome.is_ok() {
                doc.unfollow(id, cx);
            }
            outcome
        });
        match result {
            Ok(_) => {
                if !resolved {
                    self.comments.expanded.remove(&id);
                    self.comments.replies.remove(&id);
                }
                cx.notify();
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Move an outdated thread to where its anchored text moved nearby.
    fn move_comment_to_match(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(section)) = (self.comments.doc.clone(), self.diff.sections.first()) else { return };
        let text = section.diff.new.clone();
        let result = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.move_to_match(id, &text)));
        if let Err(refused) = result {
            notify(window, cx, NoticeLevel::Error, refused.to_string());
        }
        cx.notify();
    }

    /// Stop the agent working on thread `id`.
    fn stop_comment_agent(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        if let Some(doc) = self.comments.doc.clone() {
            doc.update(cx, |doc, cx| doc.stop_agent(id, cx));
            cx.notify();
        }
    }

    /// Send a reviewer finding to the file's author or add it to the review.
    fn act_on_finding(&mut self, id: ThreadId, add_only: bool, dismiss: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.comments.doc.clone() else { return };
        if dismiss {
            let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.dismiss(id)));
            cx.notify();
            return;
        }
        let to = self.comment_recipient(0, cx);
        if add_only {
            let _ = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.add_finding_to_review(id, to)));
            cx.notify();
            return;
        }
        if let Err(why) = doc.read(cx).reachable(&to, cx) {
            notify(window, cx, NoticeLevel::Error, why);
            return;
        }
        match doc.update(cx, |doc, cx| doc.edit(cx, |review| review.send_finding(id, to))) {
            Ok(sent) => self.deliver_comment_sent(doc, sent, true, window, cx),
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Apply the user's own code suggestion on thread `id` directly to disk.
    fn apply_comment_suggestion(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(section)) = (self.comments.doc.clone(), self.diff.sections.first()) else { return };
        let path = section.path.clone();
        let display = section.display.to_string();
        let current = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                notify(window, cx, NoticeLevel::Error, format!("Could not read {}: {error}", display));
                return;
            }
        };
        let edit = self.comment_edit_count(cx) + 1;
        let state = doc.read(cx).state();
        let applied = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.apply_suggestion(id, &current, edit)));
        match applied {
            Ok(applied) => {
                if let Err(error) = std::fs::write(&path, applied.text.as_bytes()) {
                    doc.update(cx, |doc, cx| doc.restore(state, cx));
                    notify(window, cx, NoticeLevel::Error, format!("Could not write {}: {error}", display));
                    return;
                }
                if self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id) {
                    self.comments.composer = None;
                }
                doc.update(cx, |doc, cx| doc.set_base(&display, Arc::from(applied.text), true, cx));
                if let Some(steer) = applied.steer {
                    let _ = doc.update(cx, |doc, cx| doc.deliver(steer, false, Vec::new(), cx));
                }
                self.refresh_diff_after_comment_edit(cx);
                cx.notify();
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Undo a suggestion applied by the user on thread `id`.
    fn undo_comment_suggestion(&mut self, id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(doc), Some(section)) = (self.comments.doc.clone(), self.diff.sections.first()) else { return };
        let path = section.path.clone();
        let display = section.display.to_string();
        let current = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                notify(window, cx, NoticeLevel::Error, format!("Could not read {}: {error}", display));
                return;
            }
        };
        let edit = self.comment_edit_count(cx) + 1;
        let state = doc.read(cx).state();
        let undone = doc.update(cx, |doc, cx| doc.edit(cx, |review| review.undo_apply(id, &current, edit)));
        match undone {
            Ok(undone) => {
                if let Err(error) = std::fs::write(&path, undone.text.as_bytes()) {
                    doc.update(cx, |doc, cx| doc.restore(state, cx));
                    notify(window, cx, NoticeLevel::Error, format!("Could not write {}: {error}", display));
                    return;
                }
                doc.update(cx, |doc, cx| doc.set_base(&display, Arc::from(undone.text), true, cx));
                if let Some(resend) = undone.resend {
                    let _ = doc.update(cx, |doc, cx| doc.deliver(resend, true, Vec::new(), cx));
                }
                self.refresh_diff_after_comment_edit(cx);
                cx.notify();
            }
            Err(refused) => notify(window, cx, NoticeLevel::Error, refused.to_string()),
        }
    }

    /// Reply input for an active thread, created lazily.
    fn comment_reply_input(&mut self, thread: &Thread, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextareaState> {
        let id = thread.id;
        let name = thread.addressed_to.as_ref().map_or("the agent", |agent| agent.name.as_str());
        let placeholder = match thread.state {
            ThreadState::Open => format!("Add to this before {name} picks it up\u{2026}"),
            ThreadState::Working => format!("Steer {name} on this thread\u{2026}"),
            _ => format!("Reply to {name}, or say what is still wrong\u{2026}"),
        };
        if let Some((input, _, shown)) = self.comments.replies.get_mut(&id) {
            if *shown != placeholder {
                input.update(cx, |input, cx| input.set_placeholder(placeholder.clone(), window, cx));
                *shown = placeholder;
            }
            return input.clone();
        }
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5).submit_on_enter(true).placeholder(placeholder.clone()));
        let sub = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { shift: false, .. } => this.send_comment_reply(id, window, cx),
            _ => {}
        });
        self.comments.replies.insert(id, (input.clone(), sub, placeholder));
        input
    }

    /// Render an inline thread card (composer, compact one-line bar, or full
    /// thread) directly inside the diff column.
    pub(super) fn render_inline_thread(&mut self, thread: &Thread, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = thread.id;
        let composing = self.comments.composer.as_ref().is_some_and(|composer| composer.thread == id);
        let card = if composing {
            self.render_comment_composer(thread, &t, cx)
        } else if thread.state == ThreadState::Draft || (thread.state.is_closed() && !self.comments.expanded.contains(&id)) {
            self.render_compact_thread(thread, &t, cx)
        } else {
            self.render_full_thread(thread, &t, window, cx)
        };
        div()
            .id(("changes-comment-slot", id.0))
            .flex_none()
            .w_full()
            .py(px(6.))
            .pl(px(56.))
            .pr(px(16.))
            .bg(t.panel_bg)
            .child(div().w_full().max_w(px(720.)).child(card))
            .into_any_element()
    }

    /// Inline composer card for a draft comment.
    fn render_comment_composer(&self, thread: &Thread, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(composer) = self.comments.composer.as_ref().filter(|composer| composer.thread == thread.id) else {
            return div().into_any_element();
        };
        let id = thread.id;
        let empty = thread.comments.last().is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none());
        let range = line_label(&thread.anchor.range);
        let recipient = thread.addressed_to.as_ref().map_or_else(|| "Flock".to_string(), |agent| agent.name.clone());
        let can_cycle = self.comment_recipients(cx).len() > 1;
        let has_suggestion = composer.suggestion.is_some();
        let body = composer.body.clone();
        let suggestion = composer.suggestion.clone();
        v_flex()
            .key_context(review::COMPOSER_CONTEXT)
            .on_action(cx.listener(|this, _: &review::CloseComposer, window, cx| {
                if this.close_comment_composer(cx) {
                    this.focus_handle.focus(window, cx);
                }
            }))
            .on_action(cx.listener(move |this, _: &review::Suggest, window, cx| {
                this.toggle_comment_suggestion(id, window, cx);
            }))
            .w_full()
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.blue, 0x70))
            .shadow(vec![t.drop_shadow(4., 14., 0x45)])
            .overflow_hidden()
            .child(
                v_flex()
                    .px(px(12.))
                    .py(px(10.))
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .items_center()
                            .child(Icon::new(IconName::MessagesSquare).size(px(13.)).text_color(t.blue))
                            .child(div().text_size(px(12.)).text_color(t.text_secondary).child("Comment on"))
                            .child(
                                div()
                                    .font_family(t.mono_font.clone())
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(range),
                            )
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("to"))
                            .child(
                                div()
                                    .id(("changes-comment-recipient", id.0))
                                    .control(accesskit::Role::Button, format!("Addressed to {recipient}"), t)
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(t.surface_active)
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .when(can_cycle, |this| {
                                        this.cursor_pointer()
                                            .hover(|this| this.bg(t.surface_active))
                                            .on_click(cx.listener(move |this, _, _, cx| this.cycle_comment_recipient(id, cx)))
                                            .managed_tooltip_at(gpui_kit::component::Placement::Top, |window, cx| {
                                                Tooltip::new("Click to address another agent").build(window, cx)
                                            })
                                    })
                                    .child(recipient),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .py(px(6.))
                            .px(px(8.))
                            .rounded(px(7.))
                            .bg(t.input_bg)
                            .border_1()
                            .border_color(t.border_default)
                            .child(Textarea::new(&body).appearance(false).xsmall().text_size(px(12.5))),
                    )
                    .when_some(suggestion, |this, input| {
                        this.child(
                            v_flex()
                                .rounded(px(7.))
                                .bg(t.panel_bg)
                                .border_1()
                                .border_color(t.border_default)
                                .overflow_hidden()
                                .child(
                                    h_flex()
                                        .px(px(8.))
                                        .py(px(4.))
                                        .bg(t.surface_subtle)
                                        .border_b_1()
                                        .border_color(t.surface_step(0.063))
                                        .child(div().text_size(px(11.)).text_color(t.text_muted).child("Suggested change"))
                                        .child(div().flex_1())
                                        .child(
                                            div()
                                                .id(("changes-comment-remove-suggest", id.0))
                                                .text_size(px(11.))
                                                .text_color(t.text_muted)
                                                .cursor_pointer()
                                                .hover(|this| this.text_color(t.text))
                                                .on_click(
                                                    cx.listener(move |this, _, window, cx| this.toggle_comment_suggestion(id, window, cx)),
                                                )
                                                .child("Remove"),
                                        ),
                                )
                                .child(
                                    div()
                                        .p(px(6.))
                                        .font_family(t.mono_font.clone())
                                        .child(Textarea::new(&input).appearance(false).xsmall().text_size(px(12.))),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(10.))
                    .py(px(7.))
                    .gap(px(6.))
                    .bg(t.surface_subtle)
                    .border_t_1()
                    .border_color(t.border_subtle)
                    .child(
                        Btn::new(("changes-comment-suggest", id.0), if has_suggestion { "Hide suggestion" } else { "Suggest" })
                            .outline()
                            .on_click(cx.listener(move |this, _, window, cx| this.toggle_comment_suggestion(id, window, cx))),
                    )
                    .child(
                        Btn::new(("changes-comment-cancel", id.0), "Cancel")
                            .outline()
                            .on_click(cx.listener(move |this, _, window, cx| this.discard_comment(id, window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Btn::new(("changes-comment-add", id.0), "Add to review")
                            .outline()
                            .disabled(empty)
                            .on_click(cx.listener(move |this, _, window, cx| this.add_comment_to_review(id, window, cx))),
                    )
                    .child(
                        Btn::new(("changes-comment-send-now", id.0), "Send now")
                            .primary()
                            .disabled(empty)
                            .on_click(cx.listener(move |this, _, window, cx| this.send_comment_now(id, window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Compact single-line bar for a kept draft or a collapsed closed thread.
    fn render_compact_thread(&self, thread: &Thread, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let id = thread.id;
        let (icon, color, label) = match thread.state {
            ThreadState::Draft => (IconName::MessageSquareText, t.blue, "Draft"),
            ThreadState::Applied => (IconName::CircleCheck, t.green, "Applied"),
            ThreadState::Dismissed => (IconName::CircleCheck, t.text_muted, "Dismissed"),
            _ => (IconName::CircleCheck, t.green, "Resolved"),
        };
        let preview = thread
            .comments
            .first()
            .map(|comment| comment.body.lines().next().unwrap_or_default().trim().to_string())
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| "Suggested change".to_string());
        let range = line_label(&thread.anchor.range);
        let mut bar = h_flex()
            .id(("changes-comment-compact", id.0))
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_subtle)
            .items_center()
            .child(Icon::new(icon).size(px(13.)).text_color(color))
            .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label))
            .child(div().flex_none().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(range))
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(preview));
        if thread.state == ThreadState::Draft {
            bar = bar
                .child(
                    Btn::new(("changes-comment-continue", id.0), "Continue")
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| this.edit_comment(id, window, cx))),
                )
                .child(
                    Btn::new(("changes-comment-discard", id.0), "Discard")
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| this.discard_comment(id, window, cx))),
                );
        } else {
            if thread.state == ThreadState::Applied {
                bar = bar.child(
                    Btn::new(("changes-comment-undo-apply", id.0), "Undo")
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| this.undo_comment_suggestion(id, window, cx))),
                );
            }
            bar = bar.child(Btn::new(("changes-comment-expand", id.0), "Show").outline().on_click(cx.listener(move |this, _, _, cx| {
                this.comments.expanded.insert(id);
                cx.notify();
            })));
        }
        bar.into_any_element()
    }

    /// Full inline thread card: comments, state pill, suggestion, working
    /// status, outdated notice, reply box, and actions.
    fn render_full_thread(&mut self, thread: &Thread, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let id = thread.id;
        let range = line_label(&thread.anchor.range);
        let border = match thread.state {
            ThreadState::Working | ThreadState::Open => with_alpha(t.blue, 0x55),
            ThreadState::ToCheck | ThreadState::Finding => with_alpha(t.yellow, 0x66),
            _ => t.border_default,
        };
        let pill = thread_state_pill(thread, t);
        let mut body = v_flex().px(px(12.)).py(px(10.)).gap(px(10.));
        for (ix, comment) in thread.comments.iter().enumerate() {
            let show_pill = if ix == 0 { pill.clone() } else { None };
            let show_range = (ix == 0).then(|| range.clone());
            body = body.child(render_comment_entry(comment, show_range, show_pill, t));
        }
        if let Some(suggestion) = thread.own_suggestion() {
            body = body.child(self.render_suggestion_block(thread, &suggestion.text, t, cx));
        }
        if thread.state == ThreadState::Working {
            let (activity, stoppable) = self.comments.doc.as_ref().and_then(|doc| doc.read(cx).flight_for(id, cx)).unwrap_or((None, false));
            let who = thread.addressed_to.as_ref().map_or("Agent", |agent| agent.name.as_str());
            let status = match activity {
                Some(activity) => format!("{who} is {activity}\u{2026}"),
                None => format!("{who} is working\u{2026}"),
            };
            body = body.child(
                h_flex()
                    .gap(px(8.))
                    .px(px(9.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .bg(with_alpha(t.blue, 0x12))
                    .items_center()
                    .child(icon_or_spinner(IconName::LoaderCircle, 13., t.blue))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(status))
                    .when(stoppable, |this| {
                        this.child(
                            Btn::new(("changes-comment-stop", id.0), "Stop")
                                .outline()
                                .on_click(cx.listener(move |this, _, _, cx| this.stop_comment_agent(id, cx))),
                        )
                    }),
            );
        }
        if let Some(outdated) = &thread.outdated
            && !thread.state.is_closed()
        {
            let move_to = outdated.move_to.clone();
            body = body.child(
                h_flex()
                    .gap(px(8.))
                    .px(px(9.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .bg(t.surface_step(0.047))
                    .items_center()
                    .child(div().flex_1().text_size(px(11.5)).text_color(t.text_muted).child("Outdated: these lines changed."))
                    .when(!move_to.is_empty(), |this| {
                        this.child(
                            Btn::new(("changes-comment-move", id.0), format!("Move to {}", line_label(&move_to)))
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.move_comment_to_match(id, window, cx))),
                        )
                    }),
            );
        }
        let footer = self.render_thread_footer(thread, t, window, cx);
        v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .child(body)
            .children(footer)
            .into_any_element()
    }

    /// Suggested replacement code block inside a thread card.
    fn render_suggestion_block(&self, thread: &Thread, text: &str, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let id = thread.id;
        let can_apply = matches!(thread.state, ThreadState::Draft | ThreadState::Pending | ThreadState::Open | ThreadState::ToCheck);
        let applied = thread.state == ThreadState::Applied;
        let lines: Vec<&str> = if text.is_empty() { Vec::new() } else { text.strip_suffix('\n').unwrap_or(text).split('\n').collect() };
        v_flex()
            .rounded(px(7.))
            .bg(t.panel_bg)
            .border_1()
            .border_color(t.border_default)
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(9.))
                    .py(px(5.))
                    .gap(px(6.))
                    .bg(t.surface_subtle)
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .items_center()
                    .child(Icon::new(IconName::Replace).size(px(12.)).text_color(t.text_muted))
                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child(if applied {
                        "Suggestion applied"
                    } else {
                        "Suggested change"
                    }))
                    .child(div().flex_1())
                    .when(can_apply, |this| {
                        this.child(
                            Btn::new(("changes-comment-apply", id.0), "Apply")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.apply_comment_suggestion(id, window, cx))),
                        )
                    })
                    .when(applied, |this| {
                        this.child(
                            Btn::new(("changes-comment-undo-applied", id.0), "Undo")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.undo_comment_suggestion(id, window, cx))),
                        )
                    }),
            )
            .child(v_flex().py(px(4.)).children(lines.into_iter().map(|line| {
                h_flex()
                    .h(px(20.))
                    .bg(with_alpha(t.green, 0x15))
                    .items_center()
                    .child(div().flex_none().w(px(3.)).h(px(16.)).ml(px(6.)).rounded(px(1.5)).bg(t.green))
                    .child(
                        div()
                            .pl(px(8.))
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(line.replace('\t', "    ")),
                    )
            })))
    }

    /// Footer actions / reply box for a thread card.
    fn render_thread_footer(&mut self, thread: &Thread, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = thread.id;
        let bar =
            || h_flex().px(px(10.)).py(px(7.)).gap(px(6.)).bg(t.surface_subtle).border_t_1().border_color(t.border_subtle).items_center();
        match thread.state {
            ThreadState::Pending => {
                let recipient = thread.addressed_to.as_ref().map_or_else(|| "Flock".to_string(), |agent| agent.name.clone());
                Some(
                    bar()
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("To {recipient}")))
                        .child(div().flex_1())
                        .child(
                            Btn::new(("changes-comment-edit", id.0), "Edit")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.edit_comment(id, window, cx))),
                        )
                        .child(
                            Btn::new(("changes-comment-remove", id.0), "Remove")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.discard_comment(id, window, cx))),
                        )
                        .child(
                            Btn::new(("changes-comment-send-pending", id.0), "Send now")
                                .primary()
                                .on_click(cx.listener(move |this, _, window, cx| this.send_comment_now(id, window, cx))),
                        )
                        .into_any_element(),
                )
            }
            ThreadState::Open | ThreadState::Working | ThreadState::ToCheck => {
                let input = self.comment_reply_input(thread, window, cx);
                let empty = input.read(cx).value().trim().is_empty();
                let resolvable = thread.state == ThreadState::ToCheck || thread.outdated.is_some();
                Some(
                    bar()
                        .child(
                            div()
                                .flex_1()
                                .py(px(4.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(t.input_bg)
                                .border_1()
                                .border_color(t.border_default)
                                .child(Textarea::new(&input).appearance(false).xsmall().text_size(px(12.))),
                        )
                        .child(
                            Btn::new(("changes-comment-reply-send", id.0), "Reply")
                                .primary()
                                .disabled(empty)
                                .on_click(cx.listener(move |this, _, window, cx| this.send_comment_reply(id, window, cx))),
                        )
                        .when(resolvable, |this| {
                            this.child(
                                Btn::new(("changes-comment-resolve", id.0), "Resolve")
                                    .outline()
                                    .on_click(cx.listener(move |this, _, window, cx| this.toggle_comment_resolved(id, window, cx))),
                            )
                        })
                        .into_any_element(),
                )
            }
            ThreadState::Finding => {
                let to = self.comment_recipient(0, cx);
                Some(
                    bar()
                        .child(
                            Btn::new(("changes-comment-finding-send", id.0), format!("Send to {}", to.name))
                                .primary()
                                .on_click(cx.listener(move |this, _, window, cx| this.act_on_finding(id, false, false, window, cx))),
                        )
                        .child(
                            Btn::new(("changes-comment-finding-add", id.0), "Add to review")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.act_on_finding(id, true, false, window, cx))),
                        )
                        .child(div().flex_1())
                        .child(
                            Btn::new(("changes-comment-finding-dismiss", id.0), "Dismiss")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.act_on_finding(id, false, true, window, cx))),
                        )
                        .into_any_element(),
                )
            }
            ThreadState::Resolved | ThreadState::Dismissed | ThreadState::Applied => Some(
                bar()
                    .child(div().flex_1())
                    .when(thread.state == ThreadState::Resolved, |this| {
                        this.child(
                            Btn::new(("changes-comment-reopen", id.0), "Reopen")
                                .outline()
                                .on_click(cx.listener(move |this, _, window, cx| this.toggle_comment_resolved(id, window, cx))),
                        )
                    })
                    .child(Btn::new(("changes-comment-hide", id.0), "Collapse").outline().on_click(cx.listener(move |this, _, _, cx| {
                        this.comments.expanded.remove(&id);
                        cx.notify();
                    })))
                    .into_any_element(),
            ),
            ThreadState::Draft => None,
        }
    }

    /// Review bar pinned under the diff: shows comment counts, sends pending
    /// comments together as one review, or tracks an answering agent.
    pub(super) fn render_review_bar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let doc = self.comments.doc.as_ref()?;
        let t = tokens(cx);
        let doc_read = doc.read(cx);
        let review = doc_read.review();
        let counts = review.counts();
        let drafts = review.threads().iter().filter(|thread| thread.state == ThreadState::Draft).count();
        let agents = review.pending_by_agent();
        let flight = doc_read.latest_flight();
        let sending = counts.pending == 0 && flight.as_ref().is_some_and(|flight| flight.sending);
        let following = counts.pending == 0 && flight.is_some() && !sending;

        let mut bar = h_flex()
            .id("changes-review-bar")
            .flex_none()
            .h(px(38.))
            .px(px(14.))
            .gap(px(8.))
            .bg(t.chrome_bg)
            .border_t_1()
            .border_color(t.border_subtle)
            .items_center();

        if let (true, Some(flight)) = (sending, &flight) {
            bar = bar
                .child(icon_or_spinner(IconName::LoaderCircle, 13., t.blue))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format!(
                    "Sending {} to {}\u{2026}",
                    format_comments(flight.threads),
                    flight.agent.name
                )))
                .child(div().flex_1());
        } else if let (true, Some(flight)) = (following, &flight) {
            let chat_session = flight.session.clone();
            bar = bar
                .child(Icon::new(IconName::CircleCheck).size(px(13.)).text_color(t.green))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(format!("Sent {} to {}", flight.threads, flight.agent.name)),
                )
                .child(comment_pill(if flight.working { "working" } else { "sent" }, t.blue, &t))
                .child(
                    div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(review::clock(flight.since)),
                )
                .when(counts.to_check > 0, |this| this.child(comment_pill(format!("{} to check", counts.to_check), t.yellow, &t)))
                .child(div().flex_1())
                .child(
                    Btn::new("changes-review-open-chat", "Open chat")
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| this.open_chat(chat_session.clone(), window, cx))),
                );
        } else if counts.comments == 0 && drafts == 0 {
            bar = bar
                .child(Icon::new(IconName::MessagesSquare).size(px(13.)).text_color(t.text_muted))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("No comments yet"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(t.text_faint)
                        .child("\u{b7} Click + on any line or press C to comment"),
                )
                .child(div().flex_1());
        } else {
            let send_label = match agents.as_slice() {
                [] => "Send review".to_string(),
                [(agent, count)] => format!("Send {count} to {}", agent.name),
                many => format!("Send {} to {} agents", many.iter().map(|(_, count)| count).sum::<usize>(), many.len()),
            };
            bar = bar
                .child(Icon::new(IconName::MessagesSquare).size(px(13.)).text_color(t.text_secondary))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(format_comments(counts.comments)))
                .when(counts.pending > 0, |this| this.child(comment_pill(format!("{} pending", counts.pending), t.blue, &t)))
                .when(counts.to_check > 0, |this| this.child(comment_pill(format!("{} to check", counts.to_check), t.yellow, &t)))
                .when(counts.findings > 0, |this| {
                    this.child(comment_pill(
                        if counts.findings == 1 { "1 finding".to_string() } else { format!("{} findings", counts.findings) },
                        t.yellow,
                        &t,
                    ))
                })
                .when(counts.outdated > 0, |this| this.child(comment_pill(format!("{} outdated", counts.outdated), t.text_muted, &t)))
                .when(drafts > 0, |this| {
                    this.child(comment_pill(if drafts == 1 { "1 draft".to_string() } else { format!("{drafts} drafts") }, t.blue, &t))
                })
                .child(div().flex_1())
                .when(!agents.is_empty(), |this| {
                    this.child(
                        Btn::new("changes-review-send", send_label)
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.send_comment_review(false, window, cx))),
                    )
                });
        }

        Some(bar.into_any_element())
    }
}

/// Compact comment count badge for file rows in the left sidebar.
pub(super) fn file_comment_badge(count: usize, to_check: bool, t: &Tokens) -> Div {
    let color = if to_check { t.yellow } else { t.blue };
    h_flex()
        .flex_none()
        .gap(px(3.))
        .px(px(5.))
        .h(px(17.))
        .rounded(px(4.))
        .bg(with_alpha(color, 0x1c))
        .text_size(px(10.5))
        .text_color(color)
        .items_center()
        .child(Icon::new(IconName::MessagesSquare).size(px(10.5)).text_color(color))
        .child(count.to_string())
}

/// Small rounded status pill (`Pending`, `Working`, `To check`, …).
fn comment_pill(label: impl Into<SharedString>, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .py(px(1.))
        .px(px(7.))
        .gap(px(5.))
        .rounded(px(12.))
        .bg(with_alpha(color, 0x1f))
        .text_size(px(11.))
        .text_color(if color == t.text_muted { t.text_muted } else { color })
        .items_center()
        .child(div().size(px(5.)).rounded_full().bg(color))
        .child(label.into())
}

fn thread_state_pill(thread: &Thread, t: &Tokens) -> Option<(SharedString, Hsla)> {
    if thread.outdated.is_some() && !thread.state.is_closed() {
        return Some(("Outdated".into(), t.text_muted));
    }
    Some(match thread.state {
        ThreadState::Draft => return None,
        ThreadState::Pending => ("Pending".into(), t.blue),
        ThreadState::Open => ("Sent".into(), t.blue),
        ThreadState::Working => ("Working".into(), t.blue),
        ThreadState::ToCheck => ("To check".into(), t.yellow),
        ThreadState::Resolved => ("Resolved".into(), t.green),
        ThreadState::Dismissed => ("Dismissed".into(), t.text_muted),
        ThreadState::Applied => ("Applied".into(), t.green),
        ThreadState::Finding => ("Finding".into(), t.yellow),
    })
}

fn render_comment_entry(comment: &Comment, range: Option<String>, pill: Option<(SharedString, Hsla)>, t: &Tokens) -> Div {
    let (name, badge_text, badge_bg, badge_ink) = match &comment.author {
        Author::User => ("You".to_string(), crate::user::letter().to_string(), t.border_default, t.text_secondary),
        Author::Agent(agent) => {
            let initial = agent.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "A".to_string());
            (agent.name.clone(), initial, with_alpha(t.purple, 0x26), t.purple)
        }
    };
    h_flex()
        .items_start()
        .gap(px(9.))
        .child(
            div()
                .flex_none()
                .size(px(20.))
                .rounded_full()
                .bg(badge_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(badge_ink)
                .child(badge_text),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                        .when_some(range, |this, range| {
                            this.child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child(range))
                        })
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(age_label(comment.time)))
                        .child(div().flex_1())
                        .when_some(pill, |this, (label, color)| this.child(comment_pill(label, color, t))),
                )
                .when(!comment.body.trim().is_empty(), |this| {
                    this.child(div().text_size(px(12.5)).line_height(px(18.)).child(inline_code_text(comment.body.trim(), t)))
                }),
        )
}

/// Render comment text with backtick spans in the monospace font.
fn inline_code_text(text: &str, t: &Tokens) -> StyledText {
    let ui = font(t.ui_font.clone());
    let mono = font(t.mono_font.clone());
    let mut shown = String::with_capacity(text.len());
    let mut runs = Vec::new();
    for (index, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        let code = index % 2 == 1;
        shown.push_str(part);
        runs.push(TextRun {
            len: part.len(),
            font: if code { mono.clone() } else { ui.clone() },
            color: t.text,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(shown).with_runs(runs)
}

fn age_label(time: Timestamp) -> String {
    let now = review::now().0;
    let seconds = (now - time.0).max(0) / 1000;
    match seconds {
        0..60 => "now".to_string(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn anchor_for_rows_picks_new_side_for_added_and_context_lines() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nb_changed\nc\nd\n";
        let diff = FileDiff::new(old.into(), new.into());
        let rows = diff.hunks[0].rows.clone();
        let added = rows.clone().find(|&r| diff.diff.row(r).kind == RowKind::Added).unwrap();
        let anchor = anchor_for_rows(&diff, added..added + 1, "src/lib.rs", 1).unwrap();
        assert_eq!(anchor.side, ReviewSide::New);
        assert_eq!(anchor.range, 1..2);
        assert_eq!(anchor.lines(), vec!["b_changed"]);
        assert!(row_matches_anchor(&diff.diff.row(added), &anchor));
        assert!(row_ends_anchor(&diff.diff.row(added), &anchor));

        // Context line can also be anchored for a comment.
        let context = rows.clone().find(|&r| diff.diff.row(r).kind == RowKind::Context).unwrap();
        let ctx_anchor = anchor_for_rows(&diff, context..context + 1, "src/lib.rs", 1).unwrap();
        assert_eq!(ctx_anchor.side, ReviewSide::New);
        assert!(row_matches_anchor(&diff.diff.row(context), &ctx_anchor));
        assert!(row_ends_anchor(&diff.diff.row(context), &ctx_anchor));
    }

    #[test]
    fn anchor_for_rows_picks_old_side_for_removed_only_selection() {
        let old = "keep\nremove_1\nremove_2\nafter\n";
        let new = "keep\nafter\n";
        let diff = FileDiff::new(old.into(), new.into());
        let rows = diff.hunks[0].rows.clone();
        let removed: Vec<usize> = rows.filter(|&r| diff.diff.row(r).kind == RowKind::Removed).collect();
        assert_eq!(removed.len(), 2);
        let anchor = anchor_for_rows(&diff, removed[0]..removed[1] + 1, "src/lib.rs", 2).unwrap();
        assert_eq!(anchor.side, ReviewSide::Old);
        assert_eq!(anchor.range, 1..3);
        assert_eq!(anchor.lines(), vec!["remove_1", "remove_2"]);
        assert!(row_matches_anchor(&diff.diff.row(removed[0]), &anchor));
        assert!(!row_ends_anchor(&diff.diff.row(removed[0]), &anchor));
        assert!(row_ends_anchor(&diff.diff.row(removed[1]), &anchor));
    }

    #[test]
    fn anchor_for_side_row_handles_both_sides() {
        let old = "one\ntwo\nthree\n";
        let new = "one\nTWO\nthree\n";
        let diff = FileDiff::new(old.into(), new.into());
        let modified = diff.hunks[0]
            .side_rows
            .clone()
            .find(|&r| diff.diff.side_row(r).old == Some(1) && diff.diff.side_row(r).new == Some(1))
            .unwrap();
        let new_anchor = anchor_for_side_row(&diff, DiffSide::New, modified, "src/a.rs", 0).unwrap();
        assert_eq!(new_anchor.side, ReviewSide::New);
        assert_eq!(new_anchor.range, 1..2);
        assert!(side_row_ends_anchor(&diff.diff.side_row(modified), &new_anchor));

        let old_anchor = anchor_for_side_row(&diff, DiffSide::Old, modified, "src/a.rs", 0).unwrap();
        assert_eq!(old_anchor.side, ReviewSide::Old);
        assert_eq!(old_anchor.range, 1..2);
        assert!(side_row_ends_anchor(&diff.diff.side_row(modified), &old_anchor));
    }

    #[test]
    fn anchor_for_rows_prefers_new_side_for_mixed_removed_and_added_selection() {
        let old = "one\nold_line\nthree\n";
        let new = "one\nnew_a\nnew_b\nthree\n";
        let diff = FileDiff::new(old.into(), new.into());
        let rows = diff.hunks[0].rows.clone();
        let removed = rows.clone().find(|&r| diff.diff.row(r).kind == RowKind::Removed).unwrap();
        let last_added = rows.rev().find(|&r| diff.diff.row(r).kind == RowKind::Added).unwrap();
        let anchor = anchor_for_rows(&diff, removed..last_added + 1, "src/lib.rs", 3).unwrap();
        assert_eq!(anchor.side, ReviewSide::New);
        assert_eq!(anchor.range, 1..3);
        assert_eq!(anchor.lines(), vec!["new_a", "new_b"]);
        assert!(!row_matches_anchor(&diff.diff.row(removed), &anchor));
        assert!(row_ends_anchor(&diff.diff.row(last_added), &anchor));
    }

    #[test]
    fn anchor_for_rows_rejects_empty_or_out_of_bounds_ranges() {
        let diff = FileDiff::new("a\n".into(), "b\n".into());
        assert!(anchor_for_rows(&diff, 0..0, "src/a.rs", 0).is_none());
        assert!(anchor_for_rows(&diff, 99..100, "src/a.rs", 0).is_none());
        assert!(anchor_for_side_row(&diff, DiffSide::New, 99, "src/a.rs", 0).is_none());
    }

    #[test]
    fn estimate_thread_height_distinguishes_composer_compact_and_full_states() {
        let mut review = dove_review::Review::new();
        let anchor = Anchor::capture("src/a.rs", ReviewSide::New, 0..1, "let x = 1;\n", 0);
        let id = ThreadId(1);
        let worker = Agent::new("s1", "Worker");
        review.start_draft(id, anchor, worker.clone(), Timestamp(0)).unwrap();
        review.edit_body(id, "Use a named constant.").unwrap();

        let draft = review.thread(id).unwrap();
        assert!(estimate_thread_height(draft, true, false) > estimate_thread_height(draft, false, false));

        review.add_to_review(id).unwrap();
        let pending = review.thread(id).unwrap();
        assert!(estimate_thread_height(pending, false, false) > 38.);

        review.send_now(id).unwrap();
        review.agent_replied(id, &worker, "Extracted into a constant.", Timestamp(1), &[]).unwrap();
        review.resolve(id).unwrap();
        let resolved = review.thread(id).unwrap();
        assert_eq!(estimate_thread_height(resolved, false, false), 38.);
        assert!(estimate_thread_height(resolved, false, true) > 38.);
    }

    #[test]
    fn format_comments_uses_singular_and_plural() {
        assert_eq!(format_comments(1), "1 comment");
        assert_eq!(format_comments(0), "0 comments");
        assert_eq!(format_comments(3), "3 comments");
    }
}
