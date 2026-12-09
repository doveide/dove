//! A pull request in the Changes view (frame pr-2): its diff, base to
//! head, with GitHub's review threads on their lines.
//!
//! The Changes view compares the PR's head with the commit where it left
//! its base, both fetched into dove's own refs ([`github::fetch`]), and
//! [`PrReview`] is the surface's host instead of the local review: each
//! thread is a card under its line (an outdated one under its file's last
//! line), with Reply and Resolve going straight to GitHub. What you write
//! on a line is a Pending draft, kept beside the repository until the
//! Submit review popover sends them all as one review.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
};

use chrono::Utc;
use dove_diff::Side;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ago, avatar, checks_pill, pill};
use crate::{
    changes::{ChangeSet, ChangeSetEvent, FileId, SideText},
    github::{self, AskFlock, Draft, GhError, PrDetail, ReviewEvent as Verdict, Side as GhSide, Thread},
    panes::{
        diff_surface::{DiffSurface, HostLine, HostSlots, LaneCell, RowRoom},
        review::{COMPOSER_CONTEXT, SPLIT_CODE, Tone, UNIFIED_CODE, action},
    },
    theme::{Tokens, tokens},
};

/// The key contexts of the Submit review popover and of a comment being
/// written: the review composer's as well, so single keys and Enter are
/// the field's, not the diff's.
const SUBMIT_KEYS: &str = "DoveReviewComposer DovePrSubmit";
const COMPOSER_KEYS: &str = "DoveReviewComposer DovePrComposer";

actions!(
    dove_pr,
    [
        /// Close the Submit review popover or the comment being written.
        Dismiss,
    ]
);

/// Escape closes the popover or the comment, from its field too (bound
/// after the review's, which would close a composer of its own).
pub(crate) fn register(cx: &mut App) {
    cx.bind_keys(
        ["DovePrSubmit", "DovePrSubmit > Input", "DovePrComposer", "DovePrComposer > Input"]
            .map(|context| KeyBinding::new("escape", Dismiss, Some(context))),
    );
}

/// Row keys: what a host row is, by its top byte.
const KEY_THREAD: u64 = 1 << 56;
const KEY_DRAFT: u64 = 2 << 56;
const KEY_COMPOSER: u64 = 3 << 56;
const KEY_KIND: u64 = 0xff << 56;

/// A card is this wide at most, with room kept right of it.
const CARD_WIDTH: f32 = 760.;
const CARD_MARGIN: f32 = 16.;

/// The comment being written on a line: a new draft, or draft `editing`
/// again.
struct Composer {
    path: String,
    side: Side,
    /// 1-based, as GitHub counts.
    line: u32,
    editing: Option<usize>,
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// The Submit review popover.
struct SubmitForm {
    input: Entity<TextareaState>,
    verdict: Verdict,
    sending: bool,
    _subscription: Subscription,
}

/// The rows the surface asks for, shared with its host slots so it can
/// read them while the review is being changed.
#[derive(Default)]
struct Rows {
    /// Rows under a line.
    lines: HashMap<FileId, Vec<HostLine>>,
    /// Rows under the file's last line: outdated threads.
    tail: HashMap<FileId, Vec<(u64, f32)>>,
}

/// What the review tells the Changes view.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrEvent {
    /// Something to tell the user in a sentence.
    Notice(SharedString),
    /// The PR is read and the Submit review popover was asked for before.
    OpenSubmit,
}

pub(crate) struct PrReview {
    root: PathBuf,
    number: u64,
    set: Entity<ChangeSet>,
    surface: WeakEntity<DiffSurface>,
    detail: Option<PrDetail>,
    error: Option<GhError>,
    drafts: Vec<Draft>,
    ids: HashMap<String, FileId>,
    paths: HashMap<FileId, String>,
    rows: Rc<RefCell<Rows>>,
    composer: Option<Composer>,
    replies: HashMap<String, (Entity<InputState>, Subscription)>,
    /// Resolved threads shown whole rather than as one line.
    opened: HashSet<String>,
    /// Threads with a reply or a resolve on its way.
    busy: HashSet<String>,
    submit: Option<SubmitForm>,
    /// Open the Submit review popover once the PR is read.
    submit_when_ready: bool,
    loading: Option<Task<()>>,
    fetching: Option<Task<()>>,
    work: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PrEvent> for PrReview {}

fn to_gh(side: Side) -> GhSide {
    match side {
        Side::Old => GhSide::Left,
        Side::New => GhSide::Right,
    }
}

fn to_diff(side: GhSide) -> Side {
    match side {
        GhSide::Left => Side::Old,
        GhSide::Right => Side::New,
    }
}

/// The index of the last line of `text`; `None` for no text.
fn last_line(text: &SideText) -> Option<usize> {
    match text {
        SideText::Text(text) if !text.is_empty() => Some(text.lines().count().saturating_sub(1)),
        _ => None,
    }
}

/// A comment's text: inline `code` in the code font, the rest as text.
fn body_text(text: &str, t: &Tokens) -> StyledText {
    let ui = font(t.ui_font.clone());
    let mono = font(t.mono_font.clone());
    let mut shown = String::with_capacity(text.len());
    let mut runs = Vec::new();
    for (index, part) in text.split('`').enumerate() {
        if part.is_empty() {
            continue;
        }
        shown.push_str(part);
        runs.push(TextRun {
            len: part.len(),
            font: if index % 2 == 1 { mono.clone() } else { ui.clone() },
            color: t.text,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(shown).with_runs(runs)
}

impl PrReview {
    pub fn new(root: PathBuf, number: u64, set: Entity<ChangeSet>, surface: &Entity<DiffSurface>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&set, |this, _, event: &ChangeSetEvent, cx| {
            if matches!(event, ChangeSetEvent::Files { .. } | ChangeSetEvent::Texts(_)) {
                this.index_files(cx);
                this.rebuild_rows(cx);
            }
        })];
        let drafts = github::drafts(&root, number);
        let mut this = Self {
            root,
            number,
            set,
            surface: surface.downgrade(),
            detail: None,
            error: None,
            drafts,
            ids: HashMap::new(),
            paths: HashMap::new(),
            rows: Rc::default(),
            composer: None,
            replies: HashMap::new(),
            opened: HashSet::new(),
            busy: HashSet::new(),
            submit: None,
            submit_when_ready: false,
            loading: None,
            fetching: None,
            work: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.index_files(cx);
        this.refresh(cx);
        this
    }

    /// "#142 Discount codes at checkout", or "#142" until it is read.
    pub fn label(&self) -> SharedString {
        match &self.detail {
            Some(detail) => format!("#{} {}", self.number, detail.summary.title).into(),
            None => format!("#{}", self.number).into(),
        }
    }

    /// The surface's host slots, drawing the PR's threads and drafts.
    pub fn host_slots(&self, this: WeakEntity<Self>) -> HostSlots {
        let (rows, set) = (self.rows.clone(), self.set.clone());
        let (row, lane, header) = (this.clone(), this.clone(), this);
        HostSlots {
            rows: Rc::new(move |file, cx| {
                let rows = rows.borrow();
                let mut lines = rows.lines.get(&file).cloned().unwrap_or_default();
                if let Some(tail) = rows.tail.get(&file).filter(|tail| !tail.is_empty())
                    && let Some(texts) = set.read(cx).texts(file)
                {
                    let end =
                        last_line(&texts.new).map(|line| (Side::New, line)).or_else(|| last_line(&texts.old).map(|line| (Side::Old, line)));
                    if let Some((side, line)) = end {
                        lines.extend(tail.iter().map(|&(key, height)| HostLine { side, line, key, height }));
                    }
                }
                lines
            }),
            row: Rc::new(move |key, room, window, cx| {
                row.upgrade().map_or_else(|| div().into_any_element(), |this| this.update(cx, |this, cx| this.row(key, room, window, cx)))
            }),
            lane: Rc::new(move |cell, _, cx| lane.upgrade().and_then(|this| this.update(cx, |this, cx| this.lane(cell, cx)))),
            fold: Rc::new(|_, _, _, _| None),
            header: Rc::new(move |file, _, cx| header.upgrade().and_then(|this| this.update(cx, |this, cx| this.badge(file, cx)))),
        }
    }

    /// Read the PR from GitHub, then fetch its head and base.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (root, number) = (self.root.clone(), self.number);
        let read = cx.background_executor().spawn(async move { github::pr(&root, number) });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| this.loaded(result, cx));
        }));
    }

    fn loaded(&mut self, result: Result<PrDetail, GhError>, cx: &mut Context<Self>) {
        self.loading = None;
        match result {
            Ok(detail) => {
                let fetch = self.detail.as_ref().is_none_or(|old| old.head_sha != detail.head_sha || old.base_sha != detail.base_sha);
                self.detail = Some(detail);
                self.error = None;
                let (root, number) = (self.root.clone(), self.number);
                self.work.push(cx.background_executor().spawn(async move { github::mark_seen(&root, number) }));
                if fetch {
                    self.fetch(cx);
                }
                if std::mem::take(&mut self.submit_when_ready) {
                    cx.emit(PrEvent::OpenSubmit);
                }
                self.rebuild_rows(cx);
            }
            Err(error) => {
                cx.emit(PrEvent::Notice(format!("#{}: {error}", self.number).into()));
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    /// Bring the PR's head and base into dove's refs; the change set is
    /// read again from them.
    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.clone() else {
            return;
        };
        let root = self.root.clone();
        let fetched = cx.background_executor().spawn(async move { github::fetch(&root, &detail) });
        self.fetching = Some(cx.spawn(async move |this, cx| {
            let result = fetched.await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = None;
                match result {
                    Ok(_) => this.set.update(cx, |set, cx| set.refresh(cx)),
                    Err(err) => cx.emit(PrEvent::Notice(format!("Could not fetch #{}: {err:#}", this.number).into())),
                }
                cx.notify();
            });
        }));
    }

    fn index_files(&mut self, cx: &App) {
        let set = self.set.read(cx);
        self.ids = set.files().iter().map(|file| (file.display.to_string(), file.id)).collect();
        self.paths = set.files().iter().map(|file| (file.id, file.display.to_string())).collect();
    }

    fn threads(&self) -> &[Thread] {
        self.detail.as_ref().map_or(&[], |detail| &detail.threads)
    }

    /// How many threads `path` has, and whether one is unresolved.
    pub fn count_on(&self, path: &str) -> (usize, bool) {
        let threads = self.threads().iter().filter(|thread| thread.path == path);
        let (count, open) = threads.fold((0, false), |(count, open), thread| (count + 1, open || !thread.resolved));
        let drafts = self.drafts.iter().filter(|draft| draft.path == path).count();
        (count + drafts, open || drafts > 0)
    }

    /// Height of a row until the surface measures it.
    fn estimate(&self, key: u64) -> f32 {
        match key & KEY_KIND {
            KEY_THREAD => self.threads().get((key & !KEY_KIND) as usize).map_or(60., |thread| {
                if thread.resolved && !self.opened.contains(&thread.id) { 44. } else { 40. + 50. * thread.comments.len() as f32 + 46. }
            }),
            KEY_DRAFT => 110.,
            _ => 130.,
        }
    }

    /// Lay out where every thread, draft and the composer go, and tell the
    /// surface.
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Rows::default();
        for (index, thread) in self.threads().iter().enumerate() {
            let Some(&file) = self.ids.get(&thread.path) else {
                continue;
            };
            let key = KEY_THREAD | index as u64;
            match thread.line.filter(|_| !thread.outdated) {
                Some(line) => rows.lines.entry(file).or_default().push(HostLine {
                    side: to_diff(thread.side),
                    line: line.saturating_sub(1) as usize,
                    key,
                    height: self.estimate(key),
                }),
                None => rows.tail.entry(file).or_default().push((key, self.estimate(key))),
            }
        }
        for (index, draft) in self.drafts.iter().enumerate() {
            let Some(&file) = self.ids.get(&draft.path) else {
                continue;
            };
            if self.composer.as_ref().is_some_and(|composer| composer.editing == Some(index)) {
                continue;
            }
            let key = KEY_DRAFT | index as u64;
            rows.lines.entry(file).or_default().push(HostLine {
                side: to_diff(draft.side),
                line: draft.line.saturating_sub(1) as usize,
                key,
                height: self.estimate(key),
            });
        }
        if let Some(composer) = &self.composer
            && let Some(&file) = self.ids.get(&composer.path)
        {
            rows.lines.entry(file).or_default().push(HostLine {
                side: composer.side,
                line: composer.line.saturating_sub(1) as usize,
                key: KEY_COMPOSER,
                height: self.estimate(KEY_COMPOSER),
            });
        }
        *self.rows.borrow_mut() = rows;
        if let Some(surface) = self.surface.upgrade() {
            surface.update(cx, |surface, cx| surface.host_changed(None, cx));
        }
        cx.notify();
    }

    fn host_changed(&self, path: &str, cx: &mut Context<Self>) {
        let file = self.ids.get(path).copied();
        if let Some(surface) = self.surface.upgrade() {
            surface.update(cx, |surface, cx| surface.host_changed(file, cx));
        }
        cx.notify();
    }

    /// Show the first thread (or draft) on `path`.
    pub fn jump_first_in(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(&file) = self.ids.get(path) else {
            return;
        };
        let first = {
            let rows = self.rows.borrow();
            rows.lines.get(&file).and_then(|lines| lines.iter().min_by_key(|line| line.line).copied())
        };
        if let (Some(line), Some(surface)) = (first, self.surface.upgrade()) {
            surface.update(cx, |surface, cx| surface.reveal_host_row(file, line.side, line.line, line.key, cx));
        }
    }

    /// Comment on `lines` of `side` of `file`: on its last line (GitHub's
    /// comments are on a line); a line with a draft edits that draft.
    pub fn comment_on(&mut self, file: FileId, side: Side, lines: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.paths.get(&file).cloned() else {
            return;
        };
        if self.detail.is_none() {
            cx.emit(PrEvent::Notice("The pull request is still being read.".into()));
            return;
        }
        let line = lines.end.max(lines.start + 1) as u32;
        let editing = self.drafts.iter().position(|draft| draft.path == path && to_diff(draft.side) == side && draft.line == line);
        self.open_composer(path, side, line, editing, window, cx);
    }

    fn open_composer(&mut self, path: String, side: Side, line: u32, editing: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let text = editing.and_then(|index| self.drafts.get(index)).map(|draft| draft.body.clone()).unwrap_or_default();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 10).submit_on_enter(true).placeholder(format!("Comment on line {line}\u{2026}"))
        });
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        let changed_path = path.clone();
        let subscription = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.host_changed(&changed_path, cx),
            InputEvent::PressEnter { secondary: false, shift: false } => this.keep_composer(window, cx),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.composer = Some(Composer { path: path.clone(), side, line, editing, input, _subscription: subscription });
        self.rebuild_rows(cx);
        if let (Some(&file), Some(surface)) = (self.ids.get(&path), self.surface.upgrade()) {
            surface.update(cx, |surface, cx| {
                surface.set_commenting(Some((file, side, (line as usize - 1)..line as usize)), cx);
                surface.show_host_row(file, KEY_COMPOSER, cx);
                surface.host_opened(file, KEY_COMPOSER, cx);
            });
        }
    }

    /// The composer's comment becomes a Pending draft (or the draft it
    /// edits changes); an empty one is dropped.
    fn keep_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.take() else {
            return;
        };
        let body = composer.input.read(cx).value().trim().to_string();
        match (composer.editing, body.is_empty()) {
            (Some(index), true) if index < self.drafts.len() => {
                self.drafts.remove(index);
            }
            (Some(index), false) if index < self.drafts.len() => self.drafts[index].body = body,
            (_, true) => {}
            (_, false) => self.drafts.push(Draft { path: composer.path, line: composer.line, side: to_gh(composer.side), body }),
        }
        self.save_drafts(cx);
        self.composer_closed(window, cx);
    }

    fn cancel_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.take().is_some() {
            self.composer_closed(window, cx);
        }
    }

    fn composer_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(surface) = self.surface.upgrade() {
            surface.update(cx, |surface, cx| surface.set_commenting(None, cx));
            let handle = surface.focus_handle(cx);
            handle.focus(window, cx);
        }
        self.rebuild_rows(cx);
    }

    fn delete_draft(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.drafts.len() {
            self.drafts.remove(index);
            self.save_drafts(cx);
            self.rebuild_rows(cx);
        }
    }

    /// Keep the drafts beside the repository (off the UI thread).
    fn save_drafts(&mut self, cx: &mut Context<Self>) {
        let (root, number, drafts) = (self.root.clone(), self.number, self.drafts.clone());
        self.work.retain(|task| !task.is_ready());
        self.work.push(cx.background_executor().spawn(async move {
            if let Err(err) = github::save_drafts(&root, number, &drafts) {
                log::warn!("pull request {number}: drafts not kept: {err}");
            }
        }));
    }

    /// The reply field of thread `id`, made the first time.
    fn reply_field(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = self.replies.get(id) {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Reply\u{2026}"));
        let thread = id.to_string();
        let subscription = cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.reply(&thread, window, cx);
            }
        });
        self.replies.insert(id.to_string(), (input.clone(), subscription));
        input
    }

    /// Post what the reply field of thread `id` holds.
    fn reply(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = self.replies.get(id) else {
            return;
        };
        let body = input.read(cx).value().trim().to_string();
        if body.is_empty() || self.busy.contains(id) {
            return;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        self.busy.insert(id.to_string());
        cx.notify();
        let (root, thread) = (self.root.clone(), id.to_string());
        let posted = cx.background_executor().spawn({
            let thread = thread.clone();
            async move { github::reply(&root, &thread, &body).map_err(|err| (err, body)) }
        });
        self.work.push(cx.spawn_in(window, async move |this, cx| {
            let result = posted.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy.remove(&thread);
                match result {
                    Ok(comment) => {
                        let path = this.detail.as_mut().and_then(|detail| {
                            let found = detail.threads.iter_mut().find(|candidate| candidate.id == thread)?;
                            found.comments.push(comment);
                            Some(found.path.clone())
                        });
                        if let Some(path) = path {
                            this.host_changed(&path, cx);
                        }
                    }
                    Err((err, body)) => {
                        // What was written stays to send again.
                        if let Some((input, _)) = this.replies.get(&thread) {
                            input.update(cx, |input, cx| input.set_value(body, window, cx));
                        }
                        cx.emit(PrEvent::Notice(format!("Reply not posted: {err}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Resolve thread `id` on GitHub, or unresolve it.
    fn toggle_resolved(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(resolved) = self.threads().iter().find(|thread| thread.id == id).map(|thread| !thread.resolved) else {
            return;
        };
        if !self.busy.insert(id.to_string()) {
            return;
        }
        cx.notify();
        let (root, thread) = (self.root.clone(), id.to_string());
        let done = cx.background_executor().spawn({
            let thread = thread.clone();
            async move { github::set_resolved(&root, &thread, resolved) }
        });
        self.work.push(cx.spawn(async move |this, cx| {
            let result = done.await;
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&thread);
                match result {
                    Ok(()) => {
                        if let Some(found) =
                            this.detail.as_mut().and_then(|detail| detail.threads.iter_mut().find(|candidate| candidate.id == thread))
                        {
                            found.resolved = resolved;
                        }
                        this.opened.remove(&thread);
                        this.rebuild_rows(cx);
                    }
                    Err(err) => cx.emit(PrEvent::Notice(
                        format!("Could not {} the thread: {err}", if resolved { "resolve" } else { "unresolve" }).into(),
                    )),
                }
                cx.notify();
            });
        }));
    }

    fn toggle_opened(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.opened.remove(id) {
            self.opened.insert(id.to_string());
        }
        self.rebuild_rows(cx);
    }

    // The Submit review popover.

    /// Open the popover (once the PR is read).
    pub fn open_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.is_none() {
            self.submit_when_ready = true;
            return;
        }
        if self.submit.is_some() {
            return;
        }
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 8).submit_on_enter(true).placeholder("Leave a comment"));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { secondary: false, shift: false } = event {
                this.send_review(window, cx);
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.submit = Some(SubmitForm { input, verdict: Verdict::Comment, sending: false, _subscription: subscription });
        cx.notify();
    }

    fn close_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submit.take().is_some() {
            if let Some(surface) = self.surface.upgrade() {
                let handle = surface.focus_handle(cx);
                handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    fn send_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.submit else {
            return;
        };
        if form.sending {
            return;
        }
        let body = form.input.read(cx).value().to_string();
        let verdict = form.verdict;
        if let Err(err) = github::review_payload(verdict, &body, &self.drafts) {
            cx.emit(PrEvent::Notice(err.to_string().into()));
            return;
        }
        form.sending = true;
        cx.notify();
        let (root, number, drafts) = (self.root.clone(), self.number, self.drafts.clone());
        let sent = cx.background_executor().spawn(async move { github::submit_review(&root, number, verdict, &body, &drafts) });
        self.work.push(cx.spawn_in(window, async move |this, cx| {
            let result = sent.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        let count = this.drafts.len();
                        this.drafts.clear();
                        this.save_drafts(cx);
                        this.close_submit(window, cx);
                        let what = match verdict {
                            Verdict::Approve => "Approved",
                            Verdict::RequestChanges => "Changes requested",
                            Verdict::Comment => "Review submitted",
                        };
                        let comments = match count {
                            0 => String::new(),
                            1 => " with 1 comment".into(),
                            count => format!(" with {count} comments"),
                        };
                        cx.emit(PrEvent::Notice(format!("{what} on #{number}{comments}.").into()));
                        this.refresh(cx);
                        this.rebuild_rows(cx);
                    }
                    Err(err) => {
                        if let Some(form) = &mut this.submit {
                            form.sending = false;
                        }
                        cx.emit(PrEvent::Notice(format!("Review not submitted: {err}").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    // Drawing.

    /// The lane beside a line: a mark where a thread or a draft is.
    fn lane(&mut self, cell: LaneCell, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let path = self.paths.get(&cell.file)?;
        let line = cell.line as u32 + 1;
        let draft = self.drafts.iter().any(|draft| &draft.path == path && to_diff(draft.side) == cell.side && draft.line == line);
        let thread = self
            .threads()
            .iter()
            .filter(|thread| &thread.path == path && !thread.outdated && to_diff(thread.side) == cell.side && thread.line == Some(line))
            .map(|thread| thread.resolved)
            .min();
        let color = match (draft, thread) {
            (true, _) => t.accent,
            (false, Some(false)) => t.warning,
            (false, Some(true)) => t.status_done,
            (false, None) if cell.hovered => {
                return Some(
                    div()
                        .relative()
                        .size_full()
                        .child(
                            div()
                                .absolute()
                                .left(px(4.))
                                .top(px(1.5))
                                .size(px(18.))
                                .rounded(px(6.))
                                .bg(t.primary)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(IconName::Plus).size(px(12.)).text_color(t.on_primary)),
                        )
                        .into_any_element(),
                );
            }
            (false, None) => return None,
        };
        Some(
            div()
                .relative()
                .size_full()
                .child(div().absolute().left(px(0.)).top_0().bottom_0().w(px(3.)).bg(color))
                .child(div().absolute().left(px(6.)).top(px(3.5)).child(Icon::new(IconName::MessageSquare).size(px(14.)).text_color(color)))
                .into_any_element(),
        )
    }

    /// The comment badge on a file's header.
    fn badge(&mut self, file: FileId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let path = self.paths.get(&file)?.clone();
        let (count, open) = self.count_on(&path);
        (count > 0).then(|| {
            crate::panes::review::badge(("pr-header-badge", file_key(file)), count, open, &tokens(cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.jump_first_in(&path, cx);
                }))
                .into_any_element()
        })
    }

    /// The row `key`, placed where the code starts in its half.
    fn row(&mut self, key: u64, room: RowRoom, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let side = match key & KEY_KIND {
            KEY_THREAD => self.threads().get((key & !KEY_KIND) as usize).map(|thread| to_diff(thread.side)),
            KEY_DRAFT => self.drafts.get((key & !KEY_KIND) as usize).map(|draft| to_diff(draft.side)),
            _ => self.composer.as_ref().map(|composer| composer.side),
        };
        let Some(side) = side else {
            return div().into_any_element();
        };
        let width = f32::from(room.width);
        let (cell_x, cell_width, code) = match room.seam.map(f32::from) {
            None => (0., width, UNIFIED_CODE),
            Some(seam) if side == Side::New => (seam, width - seam, SPLIT_CODE),
            Some(seam) => (0., seam - 1., SPLIT_CODE),
        };
        let card_width = (cell_width - code - CARD_MARGIN).clamp(260., CARD_WIDTH);
        let body = match key & KEY_KIND {
            KEY_THREAD => self.thread_card((key & !KEY_KIND) as usize, window, &t, cx),
            KEY_DRAFT => self.draft_card((key & !KEY_KIND) as usize, &t, cx),
            _ => self.composer_card(&t, cx),
        };
        div()
            .id(("pr-slot", key))
            .block_mouse_except_scroll()
            .w(px(width))
            .pt(px(6.))
            .pb(px(8.))
            .pl(px(cell_x + code))
            .child(div().w(px(card_width)).child(body))
            .into_any_element()
    }

    fn frame(border: Hsla, t: &Tokens) -> Div {
        v_flex().w_full().rounded(px(10.)).bg(Hsla { a: 1., ..t.popover_bg }).border_1().border_color(border).overflow_hidden()
    }

    fn comment_row(login: &str, when: SharedString, tag: Option<Div>, body: &str, t: &Tokens) -> Div {
        h_flex().items_start().gap(px(10.)).child(avatar(login, 22., t)).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    h_flex()
                        .h(px(20.))
                        .gap(px(10.))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(login.to_string()))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(when))
                        .children(tag),
                )
                .when(!body.trim().is_empty(), |this| {
                    this.child(div().text_size(px(13.5)).line_height(px(20.)).child(body_text(body.trim(), t)))
                }),
        )
    }

    fn thread_card(&mut self, index: usize, window: &mut Window, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(thread) = self.threads().get(index).cloned() else {
            return div().into_any_element();
        };
        let id = thread.id.clone();
        let busy = self.busy.contains(&id);
        let now = Utc::now();
        let status = if thread.outdated {
            pill(None, "Outdated", t.text_muted, t)
        } else if thread.resolved {
            pill(Some(IconName::Check), "Resolved", t.status_done, t)
        } else {
            pill(None, "Unresolved", t.warning, t)
        }
        .h(px(20.))
        .px(px(8.))
        .text_size(px(11.5));
        let first = thread.comments.first();
        // A resolved thread is one line until it is opened.
        if thread.resolved && !self.opened.contains(&id) {
            let who = first.map(|comment| comment.author.clone()).unwrap_or_default();
            let gist = first.map(|comment| comment.body.lines().next().unwrap_or_default().to_string()).unwrap_or_default();
            let open_id = id.clone();
            return Self::frame(t.border, t)
                .child(
                    h_flex()
                        .id(("pr-thread-line", index))
                        .h(px(34.))
                        .px(px(12.))
                        .gap(px(8.))
                        .cursor_pointer()
                        .hover(|style| style.bg(t.text.opacity(0.03)))
                        .child(Icon::new(IconName::Github).size(px(13.)).text_color(t.text_muted))
                        .child(status)
                        .child(
                            div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(who),
                        )
                        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text_muted).child(gist))
                        .child(div().flex_1())
                        .when(thread.comments.len() > 1, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(t.text_muted)
                                    .child(format!("{} comments", thread.comments.len())),
                            )
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_opened(&open_id, cx))),
                )
                .into_any_element();
        }
        let reply = self.reply_field(&id, window, cx);
        let toggle_id = id.clone();
        let line_note = (thread.outdated).then(|| match thread.original_line {
            Some(line) => format!("was on line {line}"),
            None => "on code that changed".into(),
        });
        let comments = thread
            .comments
            .iter()
            .map(|comment| Self::comment_row(&comment.author, ago(comment.created, now).into(), None, &comment.body, t));
        Self::frame(if thread.resolved || thread.outdated { t.border } else { t.border_strong }, t)
            .child(
                h_flex()
                    .h(px(36.))
                    .px(px(14.))
                    .gap(px(8.))
                    .child(Icon::new(IconName::Github).size(px(13.)).text_color(t.text_muted))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child("On GitHub"))
                    .child(status)
                    .children(line_note.map(|note| div().text_size(px(12.)).text_color(t.text_muted).child(note)))
                    .child(div().flex_1())
                    .when(thread.resolved, |this| {
                        let close_id = id.clone();
                        this.child(
                            action(("pr-thread-fold", index), None, "Fold", None, Tone::Ghost, true, t)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_opened(&close_id, cx))),
                        )
                    }),
            )
            .child(v_flex().px(px(14.)).pb(px(10.)).gap(px(12.)).children(comments))
            .child(
                h_flex()
                    .key_context(COMPOSER_CONTEXT)
                    .min_h(px(44.))
                    .px(px(12.))
                    .py(px(7.))
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(t.text.opacity(0.06))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(30.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .rounded(px(7.))
                            .bg(t.shadow.opacity(0.35))
                            .border_1()
                            .border_color(t.border)
                            .child(Input::new(&reply).appearance(false).small().px_0().text_size(px(13.)).disabled(busy)),
                    )
                    .child(
                        action(
                            ("pr-thread-resolve", index),
                            Some(if thread.resolved { IconName::Undo2 } else { IconName::Check }),
                            if thread.resolved { "Unresolve" } else { "Resolve" },
                            None,
                            Tone::Tinted,
                            !busy,
                            t,
                        )
                        .when(!busy, |this| {
                            this.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_resolved(&toggle_id, cx)))
                        }),
                    ),
            )
            .into_any_element()
    }

    fn draft_card(&mut self, index: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = self.drafts.get(index).cloned() else {
            return div().into_any_element();
        };
        let login = self.detail.as_ref().map_or_else(|| "you".to_string(), |detail| detail.login.clone());
        let tag = pill(None, "Pending", t.accent, t).h(px(20.)).px(px(8.)).text_size(px(11.5));
        let link = |id: (&'static str, usize), label: &'static str| {
            div().id(id).cursor_pointer().text_color(t.text_muted).hover(|style| style.text_color(t.text)).child(label)
        };
        let (path, side, line) = (draft.path.clone(), to_diff(draft.side), draft.line);
        Self::frame(t.border_strong, t)
            .child(
                v_flex()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(10.))
                    .gap(px(10.))
                    .child(
                        h_flex().items_start().gap(px(10.)).child(avatar(&login, 22., t)).child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(3.))
                                .child(
                                    h_flex()
                                        .h(px(20.))
                                        .gap(px(10.))
                                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("you"))
                                        .child(tag),
                                )
                                .child(div().text_size(px(13.5)).line_height(px(20.)).child(body_text(draft.body.trim(), t))),
                        ),
                    )
                    .child(
                        h_flex()
                            .pl(px(32.))
                            .gap(px(4.))
                            .text_size(px(12.5))
                            .text_color(t.text_muted)
                            .child("Sends with your review.")
                            .child(link(("pr-draft-edit", index), "Edit").on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_composer(path.clone(), side, line, Some(index), window, cx);
                            })))
                            .child("\u{b7}")
                            .child(
                                link(("pr-draft-delete", index), "Delete")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.delete_draft(index, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn composer_card(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let Some(composer) = &self.composer else {
            return div().into_any_element();
        };
        let input = composer.input.clone();
        let editing = composer.editing.is_some();
        let label = format!("{} line {}", if composer.side == Side::Old { "Old" } else { "New" }, composer.line);
        let login = self.detail.as_ref().map_or_else(|| "you".to_string(), |detail| detail.login.clone());
        Self::frame(t.accent_border, t)
            .key_context(COMPOSER_KEYS)
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.cancel_composer(window, cx)))
            .child(
                v_flex()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(10.))
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .h(px(20.))
                            .gap(px(10.))
                            .child(avatar(&login, 22., t))
                            .child(div().text_size(px(12.5)).text_color(t.text_secondary).child("Comment on"))
                            .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.text).child(label)),
                    )
                    .child(div().pl(px(32.)).child(Textarea::new(&input).appearance(false).xsmall().text_size(px(13.5)))),
            )
            .child(
                h_flex()
                    .h(px(40.))
                    .px(px(8.))
                    .gap(px(6.))
                    .border_t_1()
                    .border_color(t.text.opacity(0.06))
                    .child(div().pl(px(6.)).text_size(px(12.)).text_color(t.text_muted).child("Pending until you submit the review"))
                    .child(div().flex_1())
                    .child(
                        action("pr-composer-cancel", None, "Cancel", Some("Esc"), Tone::Ghost, true, t)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_composer(window, cx))),
                    )
                    .child(
                        action(
                            "pr-composer-keep",
                            None,
                            if editing { "Save" } else { "Add to review" },
                            Some("Enter"),
                            Tone::Primary,
                            true,
                            t,
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.keep_composer(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// The PR's header over the diff: title, number, who wants to merge
    /// what, checks, threads, Ask Flock, Submit review and GitHub.
    pub fn header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let number = self.number;
        let bar = h_flex().flex_none().h(px(46.)).px(px(14.)).gap(px(10.)).border_b_1().border_color(t.border).text_size(px(13.));
        let Some(detail) = &self.detail else {
            let note: SharedString = match &self.error {
                Some(error) => error.to_string().into(),
                None => "Reading the pull request through gh\u{2026}".into(),
            };
            return bar
                .child(Icon::new(IconName::GitPullRequest).size(px(16.)).text_color(t.status_done))
                .child(div().text_color(t.text_muted).child(format!("#{number}")))
                .child(div().min_w_0().truncate().text_color(if self.error.is_some() { t.danger } else { t.text_muted }).child(note))
                .into_any_element();
        };
        let summary = &detail.summary;
        let total = detail.threads.len();
        let unresolved = detail.threads.iter().filter(|thread| !thread.resolved).count();
        let threads_pill = (total > 0).then(|| {
            let label = if unresolved > 0 {
                format!("{total} thread{} \u{b7} {unresolved} unresolved", if total == 1 { "" } else { "s" })
            } else {
                format!("{total} thread{} \u{b7} all resolved", if total == 1 { "" } else { "s" })
            };
            pill(None, label, if unresolved > 0 { t.warning } else { t.status_done }, &t)
        });
        let flock = unresolved > 0 && window.is_action_available(&AskFlock { number }, cx);
        let pending = self.drafts.len();
        let url = summary.url.clone();
        let (icon, icon_color) = if summary.merged.is_some() {
            (IconName::GitMerge, t.link)
        } else if summary.draft {
            (IconName::GitPullRequestDraft, t.text_muted)
        } else {
            (IconName::GitPullRequest, t.status_done)
        };
        let submit_label: SharedString = match pending {
            0 => "Submit review".into(),
            count => format!("Submit review \u{b7} {count} pending").into(),
        };
        bar.child(Icon::new(icon).size(px(16.)).text_color(icon_color).flex_none())
            // The title and who wants to merge what give way to the pills
            // and buttons in a narrow pane.
            .child(
                div()
                    .min_w(px(60.))
                    .max_w(px(360.))
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(summary.title.clone()),
            )
            .child(div().flex_none().text_color(t.text_muted).child(format!("#{number}")))
            .child(h_flex().min_w_0().gap(px(7.)).text_color(t.text_muted).child(avatar(&summary.author, 18., &t)).child(
                div().min_w_0().truncate().child(format!("{} wants to merge {} \u{2192} {}", summary.author, summary.head, summary.base)),
            ))
            .child(div().flex_1().min_w(px(8.)))
            .children(checks_pill(summary.checks, true, &t))
            .children(threads_pill)
            .when(flock, |this| {
                this.child(
                    h_flex()
                        .id("pr-ask-flock")
                        .flex_none()
                        .h(px(30.))
                        .px(px(11.))
                        .gap(px(7.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(t.border_strong)
                        .cursor_pointer()
                        .hover(|style| style.bg(t.text.opacity(0.05)))
                        .child(Icon::new(IconName::Sparkle).size(px(14.)).text_color(t.accent))
                        .child(format!("Ask Flock to address {unresolved}"))
                        .on_click(move |_, window, cx| window.dispatch_action(Box::new(AskFlock { number }), cx)),
                )
            })
            .child(
                h_flex()
                    .id("pr-submit-open")
                    .flex_none()
                    .h(px(30.))
                    .px(px(12.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(t.primary)
                    .text_color(t.on_primary)
                    .font_weight(FontWeight::MEDIUM)
                    .hover(|style| style.opacity(0.9))
                    .child(submit_label)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        if this.submit.is_some() {
                            this.close_submit(window, cx);
                        } else {
                            this.open_submit(window, cx);
                        }
                    })),
            )
            .child(
                div()
                    .id("pr-open-github")
                    .flex_none()
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .hover(|style| style.bg(t.text.opacity(0.07)))
                    .child(Icon::new(IconName::ExternalLink).size(px(15.)).text_color(t.text_secondary))
                    .tooltip(|window, cx| Tooltip::new("Open on GitHub").build(window, cx))
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .into_any_element()
    }

    /// The Submit review popover, under the header's button.
    pub fn popover(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.submit.as_ref()?;
        let t = tokens(cx);
        let (input, verdict, sending) = (form.input.clone(), form.verdict, form.sending);
        let pending = self.drafts.len();
        // GitHub takes no verdict from a PR's author on their own PR.
        let own = self.detail.as_ref().is_some_and(|detail| detail.summary.author.eq_ignore_ascii_case(&detail.login));
        let choice = |id: &'static str, value: Verdict, label: &'static str, detail: &'static str, cx: &mut Context<Self>| {
            let enabled = value == Verdict::Comment || !own;
            let on = verdict == value;
            h_flex()
                .id(id)
                .items_start()
                .gap(px(10.))
                .py(px(3.))
                .when(enabled, |this| this.cursor_pointer())
                .when(!enabled, |this| this.opacity(0.45))
                .child(
                    div()
                        .mt(px(2.))
                        .flex_none()
                        .size(px(16.))
                        .rounded_full()
                        .border_1()
                        .border_color(if on { t.primary } else { t.text_muted })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |this| this.child(div().size(px(8.)).rounded_full().bg(t.primary))),
                )
                .child(v_flex().gap(px(1.)).child(div().text_size(px(13.5)).text_color(t.text).child(label)).child(
                    div().text_size(px(12.)).text_color(t.text_muted).child(if enabled { detail } else { "Not on your own pull request" }),
                ))
                .when(enabled, |this| {
                    this.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(form) = &mut this.submit {
                            form.verdict = value;
                            cx.notify();
                        }
                    }))
                })
        };
        let comment = choice("pr-verdict-comment", Verdict::Comment, "Comment", "General feedback, no verdict", cx);
        let approve = choice("pr-verdict-approve", Verdict::Approve, "Approve", "Ready to merge", cx);
        let changes = choice("pr-verdict-changes", Verdict::RequestChanges, "Request changes", "Must be addressed before merging", cx);
        let card = v_flex()
            .id("pr-submit")
            .key_context(SUBMIT_KEYS)
            .occlude()
            .w(px(420.))
            .p(px(16.))
            .gap(px(12.))
            .rounded(px(12.))
            .bg(Hsla { a: 1., ..t.popover_bg })
            .border_1()
            .border_color(t.border_strong)
            .shadow(vec![t.popover_shadow.clone()])
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| this.close_submit(window, cx)))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                if !this.submit.as_ref().is_some_and(|form| form.sending) {
                    this.close_submit(window, cx);
                }
            }))
            .child(v_flex().gap(px(2.)).child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Submit review")).child(
                div().text_size(px(12.5)).text_color(t.text_muted).child(match pending {
                    0 => "No pending comments".to_string(),
                    1 => "1 pending comment".to_string(),
                    count => format!("{count} pending comments"),
                }),
            ))
            .child(
                div()
                    .min_h(px(76.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(t.shadow.opacity(0.35))
                    .border_1()
                    .border_color(t.accent_border)
                    .child(Textarea::new(&input).appearance(false).xsmall().text_size(px(13.5))),
            )
            .child(v_flex().gap(px(6.)).child(comment).child(approve).child(changes))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .id("pr-submit-cancel")
                            .h(px(32.))
                            .px(px(14.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border_strong)
                            .cursor_pointer()
                            .hover(|style| style.bg(t.text.opacity(0.05)))
                            .text_size(px(13.))
                            .child("Cancel")
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_submit(window, cx))),
                    )
                    .child(
                        h_flex()
                            .id("pr-submit-send")
                            .h(px(32.))
                            .px(px(14.))
                            .gap(px(8.))
                            .rounded(px(8.))
                            .bg(if sending { t.primary.opacity(0.6) } else { t.primary })
                            .text_color(t.on_primary)
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .when(!sending, |this| this.cursor_pointer().hover(|style| style.opacity(0.9)))
                            .child(if sending { "Submitting\u{2026}" } else { "Submit review" })
                            .child(Icon::new(IconName::CornerDownLeft).size(px(13.)))
                            .when(!sending, |this| {
                                this.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send_review(window, cx)))
                            }),
                    ),
            );
        Some(deferred(div().absolute().top(px(44.)).right(px(12.)).child(card)).with_priority(1).into_any_element())
    }
}

/// A number for a file's elements.
fn file_key(file: FileId) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn the_last_line_of_a_side() {
        assert_eq!(last_line(&SideText::Text("a\nb\nc\n".into())), Some(2));
        assert_eq!(last_line(&SideText::Text("a\nb".into())), Some(1));
        assert_eq!(last_line(&SideText::Text("".into())), None);
        assert_eq!(last_line(&SideText::Absent), None);
    }

    #[test]
    fn row_keys_keep_kind_and_index_apart() {
        let key = KEY_DRAFT | 7;
        assert_eq!(key & KEY_KIND, KEY_DRAFT);
        assert_eq!(key & !KEY_KIND, 7);
        assert_ne!(KEY_THREAD | 7, key);
        assert_eq!(KEY_COMPOSER & KEY_KIND, KEY_COMPOSER);
    }
}
