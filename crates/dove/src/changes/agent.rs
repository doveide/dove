//! An agent's change as a change set: every edit of a session, the edits of
//! one turn, or a range of edits, by everyone or by one agent. Edits are
//! numbered from 1 in the order they arrived ("Edits 1–3"); the files show
//! from before the first edit in range to after the last. The set follows
//! its session: edits that arrive bump the files they touch.
//!
//! Keep and Undo settle edits: a settled edit is no longer pending, so a
//! file kept or undone leaves the change, and an edit that comes afterwards
//! shows against the text the settled ones left.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agents::{Item, ToolStatus};
use dove_diff::{FileText, RENAME_THRESHOLD, find_renames};
use gpui_kit::{Context, Entity, SharedString, Subscription, Task};

use super::{
    Actions, ChangeFile, ChangeSet, FileDraft, FileStatus, LoadState, Origin, TextSource,
    edits::{self, Edit, FileChanges, UndoPlan},
    facts,
};
use crate::{
    agents::{AgentSession, AgentSessionEvent, WorkerEdit},
    panes::agent::turns,
};

/// Whose edits a change set of a session holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// The lead's and every worker's.
    Everyone,
    /// The lead's own.
    Lead,
    /// One worker's, by name.
    Worker(Arc<str>),
}

/// Whose change "what this session did" is: its lead's, until the lead
/// hands work to a worker (a `task` call in its transcript), and
/// everyone's from then on. The transcript says so the same way before a
/// worker's first edit and after a restart, when dove no longer has the
/// workers' edits.
pub fn session_who(items: &[Item]) -> Who {
    let handed_out = items.iter().any(|item| matches!(item, Item::Tool(call) if call.kind == dove_agents::ToolKind::Task));
    if handed_out { Who::Everyone } else { Who::Lead }
}

/// Which of those edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// All of them.
    Session,
    /// The ones of the turn that holds this item (a turn is a prompt and
    /// everything up to the next; the agent block names a turn by its first
    /// item). Grows while the turn runs.
    Turn(usize),
    /// Edits `first..=last`, numbered from 1.
    Edits { first: usize, last: usize },
}

/// The edits a change set shows, of how many: "Edits 1–3" of 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditRange {
    /// Numbered from 1, both ends included.
    pub first: usize,
    pub last: usize,
    /// How many edits there are to choose from.
    pub total: usize,
}

/// Edits Keep or Undo dealt with: every edit numbered up to `all`, and for
/// single files every edit of that file up to its number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Settled {
    pub all: usize,
    pub files: HashMap<PathBuf, usize>,
}

impl Settled {
    fn covers(&self, path: &Path, number: usize) -> bool {
        number <= self.all || self.files.get(path).is_some_and(|&settled| number <= settled)
    }
}

/// Texts the user chose for a file over the edits' own, by acting on part
/// of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Override {
    /// What the old side is now: the text before, with the kept parts in.
    pub base: Option<Arc<str>>,
    /// What was written to disk, and the file's last edit then; a later
    /// edit starts from this text and replaces it.
    pub head: Option<(usize, Arc<str>)>,
}

/// What an agent's change had kept at one moment ([`ChangeSet::keep_mark`]).
#[derive(Clone, Debug)]
pub struct KeepMark {
    settled: Settled,
    overrides: HashMap<PathBuf, Override>,
}

/// A session's transcript as the derivation reads it.
pub(super) struct Transcript<'a> {
    pub items: &'a [Item],
    pub workers: &'a [WorkerEdit],
    pub cwd: &'a Path,
    /// The lead's name.
    pub lead: &'a str,
}

/// An agent's change, derived.
pub(super) struct Derived {
    pub drafts: Vec<FileDraft>,
    /// The pending change per path, for undo.
    pub changes: Vec<FileChanges>,
    /// The number of each path's last pending edit.
    pub last_edit: HashMap<PathBuf, usize>,
    pub range: Option<EditRange>,
    /// How many edits `who` made, settled or not.
    pub total: usize,
    pub title: String,
    pub against: String,
}

/// The item range of the turn that holds item `at`.
fn turn_range(items: &[Item], at: usize) -> Option<Range<usize>> {
    let shapes: Vec<turns::Shape> = items.iter().map(turns::shape).collect();
    turns::turns(&shapes).into_iter().map(|turn| turn.range).find(|range| range.contains(&at))
}

/// What the lead's and the workers' pending edits to one path say about it.
#[derive(Default)]
struct Touch {
    agents: Vec<Arc<str>>,
    editing: Option<Arc<str>>,
    last: usize,
}

/// A file's content as one number: differs when its status or either text
/// does.
fn signature(status: FileStatus, old: &TextSource, new: &TextSource) -> u64 {
    let mut hasher = DefaultHasher::new();
    status.hash(&mut hasher);
    for side in [old, new] {
        match side {
            TextSource::Memory(text) => (2u8, text).hash(&mut hasher),
            TextSource::Unknown => 1u8.hash(&mut hasher),
            _ => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// The files `ixs` of `changes` for rename pairing: each one's name and its
/// text `before` the change or after it.
fn rename_side<'a>(changes: &'a [FileChanges], names: &'a [String], ixs: &[usize], before: bool) -> Vec<FileText<'a>> {
    ixs.iter()
        .map(|&ix| FileText {
            path: &names[ix],
            text: if before { &changes[ix].before } else { &changes[ix].after }.as_deref().unwrap_or_default(),
        })
        .collect()
}

/// The change `who` made over `span` of `transcript`, less what was
/// `settled`, with the user's `overrides` in place.
pub(super) fn derive(
    transcript: &Transcript<'_>,
    who: &Who,
    span: Span,
    settled: &Settled,
    overrides: &HashMap<PathBuf, Override>,
) -> Derived {
    let Transcript { items, workers, cwd, lead } = *transcript;
    let mine = edits_of(edits::session_edits(items, workers), who);
    let total = mine.len();
    let turn = match span {
        Span::Turn(at) => Some(turn_range(items, at)),
        _ => None,
    };
    let (first, last) = match (span, &turn) {
        (Span::Session, _) => (1, total),
        (Span::Edits { first, last }, _) => (first.max(1), last.min(total)),
        (Span::Turn(_), Some(Some(range))) => {
            // A worker's edit belongs to the turn that was running when it
            // arrived, as the Changes card has it.
            let inside = |edit: &Edit<'_>| match edit.agent {
                None => range.contains(&edit.at),
                Some(_) => edit.at > range.start && edit.at <= range.end,
            };
            match (mine.iter().position(inside), mine.iter().rposition(inside)) {
                (Some(first), Some(last)) => (first + 1, last + 1),
                _ => (1, 0),
            }
        }
        (Span::Turn(_), _) => (1, 0),
    };
    let range = (first <= last).then_some(EditRange { first, last, total });

    let lead: Arc<str> = lead.into();
    let mut touched: HashMap<PathBuf, Touch> = HashMap::new();
    let mut pending: Vec<Edit<'_>> = Vec::new();
    for (ix, edit) in mine.iter().enumerate() {
        let number = ix + 1;
        if number < first || number > last {
            continue;
        }
        let Some(path) = edits::edited_path(edit.call, cwd) else {
            continue;
        };
        if settled.covers(&path, number) {
            continue;
        }
        let name = edit.agent.cloned().unwrap_or_else(|| lead.clone());
        let touch = touched.entry(path).or_default();
        touch.editing = matches!(edit.call.status, ToolStatus::Pending | ToolStatus::Running).then(|| name.clone());
        if !touch.agents.contains(&name) {
            touch.agents.push(name);
        }
        touch.last = number;
        pending.push(*edit);
    }

    let mut changes = edits::folded_edits(&pending, cwd);
    for change in &mut changes {
        let Some(chosen) = overrides.get(&change.path) else {
            continue;
        };
        if let Some(base) = &chosen.base {
            change.before = Some(base.to_string());
            change.restorable = true;
        }
        if let Some((at, head)) = &chosen.head
            && touched.get(&change.path).is_some_and(|touch| touch.last == *at)
        {
            change.after = Some(head.to_string());
        }
    }

    // A file deleted and a file created with much the same text is one file
    // that moved.
    let deleted: Vec<usize> = (0..changes.len())
        .filter(|&ix| changes[ix].before.is_some() && changes[ix].after.is_none())
        .collect();
    let created: Vec<usize> = (0..changes.len())
        .filter(|&ix| changes[ix].before.is_none() && changes[ix].restorable && changes[ix].after.is_some())
        .collect();
    let display = |path: &Path| facts::display_path(cwd, path);
    let mut moved_to: HashMap<usize, (usize, u8)> = HashMap::new();
    let mut moved_from: HashMap<usize, usize> = HashMap::new();
    if !deleted.is_empty() && !created.is_empty() {
        let names: Vec<String> = changes.iter().map(|change| display(&change.path)).collect();
        let side = |ixs: &[usize], before: bool| rename_side(&changes, &names, ixs, before);
        for pair in find_renames(&side(&deleted, true), &side(&created, false), RENAME_THRESHOLD).pairs {
            let (from, to) = (deleted[pair.from], created[pair.to]);
            moved_to.insert(to, (from, (pair.similarity * 100.0).round().clamp(0.0, 100.0) as u8));
            moved_from.insert(from, to);
        }
    }

    let memory = |text: &Option<String>| text.as_deref().map(|text| TextSource::Memory(text.into()));
    let mut drafts = Vec::with_capacity(changes.len());
    for (ix, change) in changes.iter().enumerate() {
        if moved_from.contains_key(&ix) {
            // Shown with the file it became.
            continue;
        }
        let touch = touched.get(&change.path);
        let mut agents = touch.map(|touch| touch.agents.clone()).unwrap_or_default();
        let editing = touch.and_then(|touch| touch.editing.clone());
        let new = memory(&change.after).unwrap_or(TextSource::Missing);
        let (status, old_path, old) = match moved_to.get(&ix) {
            Some(&(from, similarity)) => {
                let from = &changes[from];
                for agent in touched.get(&from.path).map(|touch| touch.agents.as_slice()).unwrap_or_default() {
                    if !agents.contains(agent) {
                        agents.push(agent.clone());
                    }
                }
                (
                    FileStatus::Renamed { similarity },
                    Some(from.path.clone()),
                    memory(&from.before).unwrap_or(TextSource::Missing),
                )
            }
            None => {
                let status = match (&change.before, &change.after) {
                    // Created and removed again inside the change, or edited
                    // back to what it was: nothing to show.
                    (None, None) if change.restorable => continue,
                    (Some(before), Some(after)) if before == after => continue,
                    (_, None) => FileStatus::Deleted,
                    (None, Some(_)) if change.restorable => FileStatus::Added,
                    (_, Some(_)) => FileStatus::Modified,
                };
                let old = match &change.before {
                    Some(before) => TextSource::Memory(before.as_str().into()),
                    None if change.restorable => TextSource::Missing,
                    None => TextSource::Unknown,
                };
                (status, (old != TextSource::Missing).then(|| change.path.clone()), old)
            }
        };
        drafts.push(FileDraft {
            old_display: match status {
                FileStatus::Renamed { .. } => old_path.as_deref().map(display),
                _ => None,
            },
            old_path,
            new_path: change.after.is_some().then(|| change.path.clone()),
            display: display(&change.path),
            status,
            agents,
            editing,
            signature: signature(status, &old, &new),
            old,
            new,
            disk: Some(change.path.clone()),
        });
    }

    let workers_in = pending.iter().any(|edit| edit.agent.is_some());
    let title = match (who, span) {
        (Who::Worker(name), _) => format!("{name}'s change"),
        (Who::Lead, _) => format!("{lead}'s change"),
        (Who::Everyone, Span::Turn(_)) => "This turn's change".to_string(),
        (Who::Everyone, _) if workers_in => format!("{lead} and its workers' change"),
        (Who::Everyone, _) => format!("{lead}'s change"),
    };
    let against = match range {
        Some(range) => format!("the files before edit {}", range.first),
        None => "the files as they were".to_string(),
    };
    Derived {
        drafts,
        changes,
        last_edit: touched.into_iter().map(|(path, touch)| (path, touch.last)).collect(),
        range,
        total,
        title,
        against,
    }
}

/// The edits of `all` that `who` made, in arrival order: edit `n` of the
/// change is the `n - 1`th.
fn edits_of<'a>(all: Vec<Edit<'a>>, who: &Who) -> Vec<Edit<'a>> {
    all.into_iter()
        .filter(|edit| match who {
            Who::Everyone => true,
            Who::Lead => edit.agent.is_none(),
            Who::Worker(name) => edit.agent == Some(name),
        })
        .collect()
}

/// A session's edits as the source of a change set.
pub(super) struct AgentOrigin {
    session: Entity<AgentSession>,
    who: Who,
    span: Span,
    settled: Settled,
    overrides: HashMap<PathBuf, Override>,
    /// What the user left of a file they wrote over and then kept (an
    /// undone line, then Keep): the number of the edit it stood for, and
    /// its text. What that edit's turn amounts to.
    kept_heads: HashMap<PathBuf, (usize, Arc<str>)>,
    /// [`edits::session_fingerprint`] of the edits last derived from.
    fingerprint: Option<u64>,
    /// The pending change per path, as last derived.
    changes: Vec<FileChanges>,
    last_edit: HashMap<PathBuf, usize>,
    /// The number of the last edit shown.
    last: usize,
    _follow: Subscription,
}

impl AgentOrigin {
    /// The pending changes of the whole set (`None`) or of `file`; `None`
    /// when that file is no longer part of it.
    pub(super) fn pending(&self, file: Option<Option<&ChangeFile>>) -> Option<Vec<FileChanges>> {
        match file {
            None => Some(self.changes.clone()),
            Some(file) => {
                let file = file?;
                let of_file = |change: &&FileChanges| {
                    file.new_path.as_deref() == Some(change.path.as_path())
                        || file.old_path.as_deref() == Some(change.path.as_path())
                };
                Some(self.changes.iter().filter(of_file).cloned().collect())
            }
        }
    }
}

impl ChangeSet {
    /// The change `who` made over `span` of `session`, followed live. Open
    /// a worker's change on its lead's session with [`Who::Worker`]: the
    /// lead's session is where a worker's edits arrive with their texts.
    pub fn agent(session: Entity<AgentSession>, who: Who, span: Span, cx: &mut Context<Self>) -> Self {
        let follow = cx.subscribe(&session, |this, _, event: &AgentSessionEvent, cx| {
            if matches!(
                event,
                AgentSessionEvent::ItemsAdded(_)
                    | AgentSessionEvent::ItemsRemoved(_)
                    | AgentSessionEvent::ItemChanged(_)
                    | AgentSessionEvent::FlockChanged
            ) {
                this.follow_agent(false, cx);
            }
        });
        let origin = AgentOrigin {
            session,
            who,
            span,
            settled: Settled::default(),
            overrides: HashMap::new(),
            kept_heads: HashMap::new(),
            fingerprint: None,
            changes: Vec::new(),
            last_edit: HashMap::new(),
            last: 0,
            _follow: follow,
        };
        let mut this = Self::new(Origin::Agent(origin), Actions::KeepUndo, LoadState::Ready, String::new(), String::new());
        this.follow_agent(true, cx);
        this
    }

    /// The session an agent's change is of, and whose edits it shows;
    /// `None` for any other change.
    pub fn agent_session(&self) -> Option<(&Entity<AgentSession>, &Who)> {
        match &self.origin {
            Origin::Agent(origin) => Some((&origin.session, &origin.who)),
            _ => None,
        }
    }

    /// Show other edits of the same agent: the range chip's choice.
    pub fn set_span(&mut self, span: Span, cx: &mut Context<Self>) {
        if let Origin::Agent(origin) = &mut self.origin
            && origin.span != span
        {
            origin.span = span;
            self.follow_agent(true, cx);
        }
    }

    /// Derive the change again when the session's edits moved (or `force`).
    pub(super) fn follow_agent(&mut self, force: bool, cx: &mut Context<Self>) {
        let Origin::Agent(origin) = &mut self.origin else {
            return;
        };
        let session = origin.session.read(cx);
        let fingerprint = edits::session_fingerprint(session.items(), session.worker_edits());
        if !force && origin.fingerprint == Some(fingerprint) {
            return;
        }
        origin.fingerprint = Some(fingerprint);
        let transcript = Transcript {
            items: session.items(),
            workers: session.worker_edits(),
            cwd: session.cwd(),
            lead: &session.info().name,
        };
        let derived = derive(&transcript, &origin.who, origin.span, &origin.settled, &origin.overrides);
        origin.changes = derived.changes;
        origin.last_edit = derived.last_edit;
        origin.last = derived.range.map_or(0, |range| range.last);
        // A rewind takes edits away: nothing past the end is settled.
        origin.settled.all = origin.settled.all.min(derived.total);
        for settled in origin.settled.files.values_mut() {
            *settled = (*settled).min(derived.total);
        }
        self.describe(derived.title, derived.against, derived.range, LoadState::Ready, cx);
        self.set_files(derived.drafts, cx);
    }

    /// Settle the whole change (`None`) or the edits of `paths`.
    fn settle_agent(&mut self, paths: Option<Vec<PathBuf>>, cx: &mut Context<Self>) {
        let Origin::Agent(origin) = &mut self.origin else {
            return;
        };
        match paths {
            None => {
                origin.settled.all = origin.settled.all.max(origin.last);
                origin.overrides.clear();
            }
            Some(paths) => {
                for path in paths {
                    origin.overrides.remove(&path);
                    if let Some(&last) = origin.last_edit.get(&path) {
                        origin.settled.files.insert(path, last);
                    }
                }
            }
        }
        self.follow_agent(true, cx);
    }

    /// The paths behind `file` (both ends of a rename); `None` for the
    /// whole change. An error when the file left the change.
    fn agent_paths(&self, file: Option<super::FileId>) -> Result<Option<Vec<PathBuf>>, SharedString> {
        let Some(id) = file else {
            return Ok(None);
        };
        let file = self.table.file(id).ok_or(super::GONE)?;
        Ok(Some(file.new_path.iter().chain(&file.old_path).cloned().collect()))
    }

    pub(super) fn keep_agent(&mut self, file: Option<super::FileId>, cx: &mut Context<Self>) -> Result<(), SharedString> {
        let paths = self.agent_paths(file)?;
        if let Origin::Agent(AgentOrigin { overrides, kept_heads, .. }) = &mut self.origin {
            for (path, chosen) in overrides.iter() {
                if let Some(head) = &chosen.head
                    && paths.as_ref().is_none_or(|paths| paths.contains(path))
                {
                    kept_heads.insert(path.clone(), head.clone());
                }
            }
        }
        self.settle_agent(paths, cx);
        Ok(())
    }

    /// Put files back as `plan` says, off the UI thread, then settle them
    /// whether or not every write worked (as the Changes card does): the
    /// error names the files that could not be restored. What the files
    /// held and which edits were pending is kept, so the undo can be taken
    /// back ([`Self::put_back`]).
    pub(super) fn undo_agent(&mut self, file: Option<super::FileId>, plan: UndoPlan, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let paths = match self.agent_paths(file) {
            Ok(paths) => paths,
            Err(err) => return Task::ready(Err(err)),
        };
        let Origin::Agent(origin) = &self.origin else {
            return Task::ready(Err(super::GONE.into()));
        };
        let settled = origin.settled.clone();
        let what: SharedString = match file.and_then(|id| self.table.file(id)) {
            Some(file) => super::parts::files_named(&[file]),
            None => match plan.len() {
                1 => "1 file".into(),
                files => format!("{files} files").into(),
            },
        };
        let written: Vec<PathBuf> = plan.steps.iter().map(|(path, _)| path.clone()).collect();
        let restore = cx.background_executor().spawn(async move { super::parts::snapshotted(&written, || edits::apply_undo(&plan)) });
        cx.spawn(async move |this, cx| {
            let (snapshots, errors) = restore.await;
            let _ = this.update(cx, |this, cx| {
                this.settle_agent(paths, cx);
                if !snapshots.is_empty() {
                    this.remember_undone(what, snapshots, settled, cx);
                }
            });
            if errors.is_empty() {
                Ok(())
            } else {
                Err(format!("Couldn't restore {}", errors.join("; ")).into())
            }
        })
    }

    /// Make the edits pending again that were pending when `settled` was
    /// noted: an undo of them was taken back.
    pub(super) fn unsettle_agent(&mut self, settled: Settled, cx: &mut Context<Self>) {
        if let Origin::Agent(origin) = &mut self.origin {
            origin.settled = settled;
            self.follow_agent(true, cx);
        }
    }

    /// What is kept now, to take a later Keep back with
    /// [`Self::take_back_keep`]; `None` for any change but an agent's.
    pub fn keep_mark(&self) -> Option<KeepMark> {
        let Origin::Agent(origin) = &self.origin else {
            return None;
        };
        Some(KeepMark { settled: origin.settled.clone(), overrides: origin.overrides.clone() })
    }

    /// Make pending again what was kept since `mark` ("Kept 3 files ·
    /// Undo"). Nothing on disk changes: keeping wrote nothing.
    pub fn take_back_keep(&mut self, mark: KeepMark, cx: &mut Context<Self>) {
        if let Origin::Agent(origin) = &mut self.origin {
            origin.settled = mark.settled;
            origin.overrides = mark.overrides;
            self.follow_agent(true, cx);
        }
    }

    /// `text` was written over `path`: show it as the new side until the
    /// agent edits the file again.
    pub(super) fn agent_wrote(&mut self, path: PathBuf, text: String, cx: &mut Context<Self>) {
        let Origin::Agent(origin) = &mut self.origin else {
            return;
        };
        let last = origin.last_edit.get(&path).copied().unwrap_or(0);
        origin.overrides.entry(path).or_default().head = Some((last, text.into()));
        self.follow_agent(true, cx);
    }

    /// `text` is the old side of `path` from now on.
    pub(super) fn agent_kept_text(&mut self, path: PathBuf, text: String, cx: &mut Context<Self>) {
        let Origin::Agent(origin) = &mut self.origin else {
            return;
        };
        keep_base(&mut origin.settled, &mut origin.overrides, &origin.changes, &origin.last_edit, path, text);
        self.follow_agent(true, cx);
    }

    /// The number of the last edit of `file` this change shows: the edit
    /// that left its new side as it is. `None` for any other change.
    pub fn last_edit_of(&self, file: super::FileId) -> Option<usize> {
        let Origin::Agent(origin) = &self.origin else {
            return None;
        };
        origin.last_edit.get(self.table.file(file)?.disk_path()?).copied()
    }

    /// Whether this agent's change shows only some of its edits (a range,
    /// or one edit opened from a review thread) rather than all of them.
    pub fn shows_part(&self) -> bool {
        matches!(&self.origin, Origin::Agent(_)) && self.range().is_some_and(|range| range.first != 1 || range.last != range.total)
    }

    /// What the edits `numbers` (counted as this change counts its edits)
    /// did: the files they touched, in the order first touched, each with
    /// the lines it gained and lost over those edits. Empty for any other
    /// change.
    pub fn edit_files(&self, numbers: &[usize], cx: &gpui_kit::App) -> Vec<(String, usize, usize)> {
        let Origin::Agent(origin) = &self.origin else {
            return Vec::new();
        };
        let session = origin.session.read(cx);
        let mine = edits_of(edits::session_edits(session.items(), session.worker_edits()), &origin.who);
        let picked: Vec<Edit<'_>> = numbers.iter().filter_map(|&number| mine.get(number.checked_sub(1)?).copied()).collect();
        edits::folded_edits(&picked, session.cwd())
            .into_iter()
            .map(|file| {
                let (added, removed) = edits::line_counts(file.before.as_deref(), file.after.as_deref().unwrap_or_default());
                (facts::display_path(session.cwd(), &file.path), added, removed)
            })
            .collect()
    }

    /// The files the lead edited in items `turn` with an edit of that turn
    /// still pending (neither kept nor undone), in the order first edited.
    /// A chat marks the turn's other files kept, though a later turn may
    /// have edited them again since. Empty for any other change.
    pub fn pending_in_turn(&self, turn: Range<usize>, cx: &gpui_kit::App) -> Vec<PathBuf> {
        let Origin::Agent(origin) = &self.origin else {
            return Vec::new();
        };
        let session = origin.session.read(cx);
        pending_in(edits::session_edits(session.items(), session.worker_edits()), &origin.who, &origin.settled, turn, session.cwd())
    }

    /// `files` (changed in items `turn`, as [`edits::turn_changes`] counts
    /// them) with the lines they gained and lost as the user left them: a
    /// file they wrote over (an undone line), kept or not, counts what is
    /// in it now, when the edit they wrote over is of `turn`.
    pub(crate) fn recount(&self, files: &mut [FileChanges], turn: Range<usize>, cx: &gpui_kit::App) {
        let Origin::Agent(origin) = &self.origin else {
            return;
        };
        let session = origin.session.read(cx);
        let mine = edits_of(edits::session_edits(session.items(), session.worker_edits()), &origin.who);
        for file in files {
            let left = origin.overrides.get(&file.path).and_then(|chosen| chosen.head.as_ref()).or_else(|| origin.kept_heads.get(&file.path));
            let Some((number, text)) = left else { continue };
            if number.checked_sub(1).and_then(|ix| mine.get(ix)).is_some_and(|edit| turn.contains(&edit.at)) {
                (file.added, file.removed) = edits::line_counts(file.before.as_deref(), text);
            }
        }
    }
}

/// The paths of the lead's edits in items `turn` that `settled` does not
/// cover, numbering `all` as a change set of `who` numbers its edits.
fn pending_in(all: Vec<Edit<'_>>, who: &Who, settled: &Settled, turn: Range<usize>, cwd: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for (ix, edit) in edits_of(all, who).iter().enumerate() {
        if edit.agent.is_some() || !turn.contains(&edit.at) {
            continue;
        }
        let Some(path) = edits::edited_path(edit.call, cwd) else {
            continue;
        };
        if !settled.covers(&path, ix + 1) && !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Take `text` as `path`'s old side. When that is all of its pending change
/// (every part kept, none of it written over), its edits are settled
/// instead, as Keep on the file settles them: a turn that made them reads
/// kept though a later edit of the file waits.
fn keep_base(settled: &mut Settled, overrides: &mut HashMap<PathBuf, Override>, changes: &[FileChanges], last_edit: &HashMap<PathBuf, usize>, path: PathBuf, text: String) {
    let written_over = overrides.get(&path).is_some_and(|chosen| chosen.head.is_some());
    let whole = changes.iter().find(|change| change.path == path).and_then(|change| change.after.as_deref()).is_some_and(|after| edits::same_text(after, &text));
    if let Some(&last) = last_edit.get(&path)
        && whole
        && !written_over
    {
        overrides.remove(&path);
        settled.files.insert(path, last);
    } else {
        overrides.entry(path).or_default().base = Some(text.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::edits::tests::{edit, user};
    use core::prelude::v1::test;
    use dove_agents::ToolKind;

    #[test]
    fn a_session_is_its_leads_until_work_is_handed_out() {
        let lead_edit = Item::Tool(edit("e1", "/p/a.rs", Some("a\n"), "b\n"));
        assert_eq!(session_who(&[]), Who::Lead);
        assert_eq!(session_who(&[user("u1"), lead_edit.clone()]), Who::Lead);
        // The `task` call alone says so: no worker has edited yet, and
        // after a restart none of their edits is known.
        let mut task = edit("t1", "/p/a.rs", None, "");
        (task.kind, task.diff) = (ToolKind::Task, None);
        assert_eq!(session_who(&[user("u1"), lead_edit, Item::Tool(task)]), Who::Everyone);
    }

    fn worker(agent: &str, call: dove_agents::ToolCall, after_item: usize) -> WorkerEdit {
        WorkerEdit { agent: agent.into(), call, after_item, held: false }
    }

    fn delete(id: &str, path: &str, old: Option<&str>) -> dove_agents::ToolCall {
        let mut call = edit(id, path, old, "");
        call.kind = ToolKind::Delete;
        if old.is_none() {
            call.diff = None;
        }
        call
    }

    /// Two turns: the lead edits `a.rs` in each and creates `new.rs` in the
    /// second; a worker edits `b.rs` during each turn.
    fn session() -> (Vec<Item>, Vec<WorkerEdit>) {
        let items = vec![
            user("u1"),
            Item::Tool(edit("e1", "src/a.rs", Some("0\n"), "1\n")),
            user("u2"),
            Item::Tool(edit("e2", "src/a.rs", Some("1\n"), "2\n")),
            Item::Tool(edit("e3", "src/a.rs", Some("2\n"), "2\n3\n")),
            Item::Tool(edit("e4", "new.rs", None, "x\n")),
        ];
        let workers = vec![
            worker("Worker", edit("w1", "src/b.rs", Some("b\n"), "B\n"), 2),
            worker("Worker", edit("w2", "src/b.rs", Some("B\n"), "BB\n"), 4),
        ];
        (items, workers)
    }

    fn derived(items: &[Item], workers: &[WorkerEdit], who: Who, span: Span, settled: &Settled, overrides: &HashMap<PathBuf, Override>) -> Derived {
        let transcript = Transcript { items, workers, cwd: Path::new("/repo"), lead: "Flock" };
        derive(&transcript, &who, span, settled, overrides)
    }

    #[test]
    fn a_turns_file_kept_stays_kept_when_a_later_turn_edits_it_again() {
        let (items, workers) = session();
        let pending = |settled: &Settled, turn: Range<usize>| {
            pending_in(edits::session_edits(&items, &workers), &Who::Everyone, settled, turn, Path::new("/repo"))
        };
        let (a, new) = (PathBuf::from("/repo/src/a.rs"), PathBuf::from("/repo/new.rs"));
        // Nothing kept: each turn waits on what it edited (the worker's
        // b.rs is not the lead's turn).
        assert_eq!(pending(&Settled::default(), 0..2), std::slice::from_ref(&a));
        assert_eq!(pending(&Settled::default(), 2..6), [a.clone(), new.clone()]);
        // a.rs kept after the first turn (edit 1); the second edits it
        // again: the first turn's a.rs is kept, the second's waits.
        let kept_first = Settled { all: 0, files: HashMap::from([(a.clone(), 1)]) };
        assert!(pending(&kept_first, 0..2).is_empty());
        assert_eq!(pending(&kept_first, 2..6), [a.clone(), new.clone()]);
        // Keeping everything through edit 5 leaves only new.rs (edit 6).
        let through_five = Settled { all: 5, files: HashMap::new() };
        assert_eq!(pending(&through_five, 2..6), [new]);
    }

    fn open(items: &[Item], workers: &[WorkerEdit], who: Who, span: Span) -> Derived {
        derived(items, workers, who, span, &Settled::default(), &HashMap::new())
    }

    fn text(source: &TextSource) -> Option<&str> {
        match source {
            TextSource::Memory(text) => Some(text),
            _ => None,
        }
    }

    /// `(display, status, old text, new text)` of each file, by path.
    fn shown(derived: &Derived) -> Vec<(&str, FileStatus, Option<&str>, Option<&str>)> {
        let mut files: Vec<_> = derived
            .drafts
            .iter()
            .map(|draft| (draft.display.as_str(), draft.status, text(&draft.old), text(&draft.new)))
            .collect();
        files.sort_by_key(|file| file.0);
        files
    }

    #[test]
    fn a_session_shows_every_file_from_before_its_first_edit_to_after_its_last() {
        let (items, workers) = session();
        let change = open(&items, &workers, Who::Everyone, Span::Session);
        assert_eq!(
            shown(&change),
            vec![
                ("new.rs", FileStatus::Added, None, Some("x\n")),
                ("src/a.rs", FileStatus::Modified, Some("0\n"), Some("2\n3\n")),
                ("src/b.rs", FileStatus::Modified, Some("b\n"), Some("BB\n")),
            ]
        );
        // Arrival order: e1, w1, e2, w2, e3, e4.
        assert_eq!(change.range, Some(EditRange { first: 1, last: 6, total: 6 }));
        assert_eq!(change.title, "Flock and its workers' change");
        assert_eq!(change.against, "the files before edit 1");
        let draft = |path: &str| change.drafts.iter().find(|draft| draft.display == path).unwrap();
        assert_eq!(draft("src/a.rs").agents, vec![Arc::<str>::from("Flock")]);
        assert_eq!(draft("src/b.rs").agents, vec![Arc::<str>::from("Worker")]);
        assert_eq!(draft("src/a.rs").old_path, Some(PathBuf::from("/repo/src/a.rs")));
        assert_eq!(draft("new.rs").old_path, None);
        assert_eq!(draft("new.rs").new_path, Some(PathBuf::from("/repo/new.rs")));
        assert_eq!(change.last_edit[Path::new("/repo/src/a.rs")], 5);
    }

    /// The reel's flow: Server, Web and Tests editing at once, each edit
    /// arriving live. Every agent numbers its items alone, so their edits
    /// share ids (`dove-tool-3` in each).
    fn flock_of_three() -> crate::agents::AgentSession {
        use crate::agents::tests::{apply, session};
        let tool = |agent: &str, call| dove_agents::Event::WorkerTool { agent: agent.into(), call, held: false };
        let mut session = session();
        apply(
            &mut session,
            vec![
                tool("Server", edit("dove-tool-3", "server/discount.js", None, "codes\n")),
                tool("Web", edit("dove-tool-3", "web/index.html", Some("<cart>\n"), "<cart>\n<code>\n")),
                tool("Tests", edit("dove-tool-3", "tests/discount.test.js", None, "t1\nt2\n")),
                tool("Server", edit("dove-tool-4", "server/index.js", Some("api\n"), "api\ndiscount\n")),
                tool("Web", edit("dove-tool-4", "web/app.js", Some("cart\n"), "cart\napply\n")),
            ],
        );
        session
    }

    #[test]
    fn the_flock_change_has_every_file_any_worker_edited() {
        let session = flock_of_three();
        let change = open(session.items(), session.worker_edits(), Who::Everyone, Span::Session);
        assert_eq!(
            shown(&change),
            vec![
                ("server/discount.js", FileStatus::Added, None, Some("codes\n")),
                ("server/index.js", FileStatus::Modified, Some("api\n"), Some("api\ndiscount\n")),
                ("tests/discount.test.js", FileStatus::Added, None, Some("t1\nt2\n")),
                ("web/app.js", FileStatus::Modified, Some("cart\n"), Some("cart\napply\n")),
                ("web/index.html", FileStatus::Modified, Some("<cart>\n"), Some("<cart>\n<code>\n")),
            ]
        );
        let draft = |path: &str| change.drafts.iter().find(|draft| draft.display == path).unwrap();
        assert_eq!(draft("web/index.html").agents, vec![Arc::<str>::from("Web")]);
        assert_eq!(draft("tests/discount.test.js").agents, vec![Arc::<str>::from("Tests")]);
    }

    #[test]
    fn each_workers_change_is_its_own_edits() {
        // The watch view's Diff: one worker's change.
        let session = flock_of_three();
        let of = |name: &str| {
            let change = open(session.items(), session.worker_edits(), Who::Worker(name.into()), Span::Session);
            shown(&change).into_iter().map(|(path, ..)| path.to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(of("Server"), ["server/discount.js", "server/index.js"]);
        assert_eq!(of("Web"), ["web/app.js", "web/index.html"]);
        assert_eq!(of("Tests"), ["tests/discount.test.js"]);
    }

    #[test]
    fn a_turn_and_an_edit_range_show_only_their_edits() {
        let (items, workers) = session();
        // The second turn: e2, w2, e3, e4, numbered 3 to 6. The worker's
        // first edit arrived during the first turn.
        let turn = open(&items, &workers, Who::Everyone, Span::Turn(2));
        assert_eq!(turn.range, Some(EditRange { first: 3, last: 6, total: 6 }));
        assert_eq!(turn.title, "This turn's change");
        assert_eq!(turn.against, "the files before edit 3");
        assert_eq!(
            shown(&turn),
            vec![
                ("new.rs", FileStatus::Added, None, Some("x\n")),
                ("src/a.rs", FileStatus::Modified, Some("1\n"), Some("2\n3\n")),
                ("src/b.rs", FileStatus::Modified, Some("B\n"), Some("BB\n")),
            ]
        );
        // Any item of the turn names it.
        assert_eq!(open(&items, &workers, Who::Everyone, Span::Turn(4)).range, turn.range);
        let first = open(&items, &workers, Who::Everyone, Span::Turn(0));
        assert_eq!(first.range, Some(EditRange { first: 1, last: 2, total: 6 }));
        assert_eq!(open(&items, &workers, Who::Everyone, Span::Turn(99)).range, None);

        // Edits 2–3: the worker's first and the lead's second.
        let range = open(&items, &workers, Who::Everyone, Span::Edits { first: 2, last: 3 });
        assert_eq!(
            shown(&range),
            vec![
                ("src/a.rs", FileStatus::Modified, Some("1\n"), Some("2\n")),
                ("src/b.rs", FileStatus::Modified, Some("b\n"), Some("B\n")),
            ]
        );
        assert_eq!(range.against, "the files before edit 2");
        // A range past the end is clamped; an empty one shows nothing.
        let clamped = open(&items, &workers, Who::Everyone, Span::Edits { first: 6, last: 40 });
        assert_eq!(clamped.range, Some(EditRange { first: 6, last: 6, total: 6 }));
        assert_eq!(shown(&clamped), vec![("new.rs", FileStatus::Added, None, Some("x\n"))]);
        let empty = open(&items, &workers, Who::Everyone, Span::Edits { first: 9, last: 12 });
        assert_eq!((empty.range, empty.drafts.len()), (None, 0));
        assert_eq!(empty.against, "the files as they were");
    }

    #[test]
    fn one_agents_edits_are_numbered_on_their_own() {
        let (items, workers) = session();
        let worker = open(&items, &workers, Who::Worker("Worker".into()), Span::Session);
        assert_eq!(worker.range, Some(EditRange { first: 1, last: 2, total: 2 }));
        assert_eq!(worker.title, "Worker's change");
        assert_eq!(shown(&worker), vec![("src/b.rs", FileStatus::Modified, Some("b\n"), Some("BB\n"))]);
        let second = open(&items, &workers, Who::Worker("Worker".into()), Span::Edits { first: 2, last: 2 });
        assert_eq!(shown(&second), vec![("src/b.rs", FileStatus::Modified, Some("B\n"), Some("BB\n"))]);

        let lead = open(&items, &workers, Who::Lead, Span::Session);
        assert_eq!(lead.range, Some(EditRange { first: 1, last: 4, total: 4 }));
        assert_eq!(lead.title, "Flock's change");
        assert_eq!(shown(&lead).len(), 2);
        // Without workers in it, everyone's change is the lead's.
        assert_eq!(open(&items, &[], Who::Everyone, Span::Session).title, "Flock's change");
        assert_eq!(open(&items, &workers, Who::Worker("Nobody".into()), Span::Session).range, None);
    }

    #[test]
    fn created_deleted_and_re_edited_files() {
        let mut running = edit("e5", "src/live.rs", Some("l\n"), "L\n");
        running.status = ToolStatus::Running;
        let mut failed = edit("bad", "src/failed.rs", Some("f\n"), "F\n");
        failed.status = ToolStatus::Failed;
        let items = vec![
            user("u1"),
            // Created, then edited: still added, with the latest text.
            Item::Tool(edit("e1", "made.rs", None, "one\n")),
            Item::Tool(edit("e2", "made.rs", Some("one\n"), "one\ntwo\n")),
            // Deleted with its text known, and without.
            Item::Tool(delete("e3", "old.rs", Some("old\n"))),
            Item::Tool(delete("e4", "lost.rs", None)),
            // Created and removed again: nothing changed.
            Item::Tool(edit("e6", "scratch.rs", None, "s\n")),
            Item::Tool(delete("e7", "scratch.rs", Some("s\n"))),
            // Edited and edited back.
            Item::Tool(edit("e8", "same.rs", Some("same\n"), "other\n")),
            Item::Tool(edit("e9", "same.rs", Some("other\n"), "same\n")),
            Item::Tool(running),
            Item::Tool(failed),
        ];
        let change = open(&items, &[], Who::Everyone, Span::Session);
        assert_eq!(
            shown(&change),
            vec![
                ("lost.rs", FileStatus::Deleted, None, None),
                ("made.rs", FileStatus::Added, None, Some("one\ntwo\n")),
                ("old.rs", FileStatus::Deleted, Some("old\n"), None),
                ("src/live.rs", FileStatus::Modified, Some("l\n"), Some("L\n")),
            ]
        );
        let draft = |path: &str| change.drafts.iter().find(|draft| draft.display == path).unwrap();
        assert_eq!(draft("lost.rs").old, TextSource::Unknown);
        assert_eq!(draft("made.rs").old, TextSource::Missing);
        assert_eq!(draft("old.rs").new, TextSource::Missing);
        assert_eq!(draft("old.rs").new_path, None);
        assert_eq!(draft("src/live.rs").editing.as_deref(), Some("Flock"));
        assert_eq!(draft("made.rs").editing, None);
        // Undo still knows every file, the ones not shown included.
        assert_eq!(change.changes.len(), 6);

        // The same edits again leave every signature alone; a new edit moves
        // only its file's.
        let again = open(&items, &[], Who::Everyone, Span::Session);
        let signatures = |derived: &Derived| -> HashMap<String, u64> {
            derived.drafts.iter().map(|draft| (draft.display.clone(), draft.signature)).collect()
        };
        assert_eq!(signatures(&change), signatures(&again));
        let mut more = items.clone();
        more.push(Item::Tool(edit("e10", "made.rs", Some("one\ntwo\n"), "one\ntwo\nthree\n")));
        let (before, after) = (signatures(&change), signatures(&open(&more, &[], Who::Everyone, Span::Session)));
        let moved: Vec<&String> = before.keys().filter(|path| before[*path] != after[*path]).collect();
        assert_eq!(moved, ["made.rs"]);
    }

    #[test]
    fn a_file_deleted_and_created_alike_is_a_rename() {
        let body: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let moved = body.replace("line 3\n", "line three\n");
        let items = vec![
            user("u1"),
            Item::Tool(delete("e1", "src/old_name.rs", Some(&body))),
            Item::Tool(edit("e2", "src/new_name.rs", None, &moved)),
            Item::Tool(edit("e3", "src/other.rs", None, "nothing alike\n")),
        ];
        let workers = vec![worker("Worker", edit("w1", "src/new_name.rs", Some(&moved), &moved.replace("line 4\n", "line four\n")), 3)];
        let change = open(&items, &workers, Who::Everyone, Span::Session);
        assert_eq!(change.drafts.len(), 2);
        let renamed = change.drafts.iter().find(|draft| draft.display == "src/new_name.rs").unwrap();
        assert!(matches!(renamed.status, FileStatus::Renamed { similarity } if (80..100).contains(&similarity)));
        assert_eq!(renamed.old_display.as_deref(), Some("src/old_name.rs"));
        assert_eq!(renamed.old_path, Some(PathBuf::from("/repo/src/old_name.rs")));
        assert_eq!(text(&renamed.old), Some(body.as_str()));
        assert_eq!(renamed.agents, vec![Arc::<str>::from("Flock"), Arc::<str>::from("Worker")]);
        // Undo still restores the old file and removes the new one.
        assert_eq!(change.changes.len(), 3);
    }

    #[test]
    fn settled_edits_leave_the_change_and_later_ones_show_against_them() {
        let (items, workers) = session();
        let a = PathBuf::from("/repo/src/a.rs");
        // Keep everything up to edit 4 (e1, w1, e2, w2).
        let settled = Settled { all: 4, files: HashMap::new() };
        let change = derived(&items, &workers, Who::Everyone, Span::Session, &settled, &HashMap::new());
        assert_eq!(
            shown(&change),
            vec![
                ("new.rs", FileStatus::Added, None, Some("x\n")),
                ("src/a.rs", FileStatus::Modified, Some("2\n"), Some("2\n3\n")),
            ]
        );
        // The range still names every edit of the session.
        assert_eq!(change.range, Some(EditRange { first: 1, last: 6, total: 6 }));

        // Keep one file through its last edit: it leaves, the rest stay.
        let settled = Settled { all: 0, files: HashMap::from([(a.clone(), 5)]) };
        let change = derived(&items, &workers, Who::Everyone, Span::Session, &settled, &HashMap::new());
        assert_eq!(shown(&change).iter().map(|file| file.0).collect::<Vec<_>>(), ["new.rs", "src/b.rs"]);
        // An edit after that shows against what was kept.
        let mut more = items.clone();
        more.push(Item::Tool(edit("e5", "src/a.rs", Some("2\n3\n"), "2\n3\n4\n")));
        let change = derived(&more, &workers, Who::Everyone, Span::Session, &settled, &HashMap::new());
        let a_now = shown(&change).into_iter().find(|file| file.0 == "src/a.rs").unwrap();
        assert_eq!((a_now.2, a_now.3), (Some("2\n3\n"), Some("2\n3\n4\n")));
    }

    #[test]
    fn a_part_kept_moves_the_old_side_and_a_part_undone_the_new() {
        let (items, workers) = session();
        let a = PathBuf::from("/repo/src/a.rs");
        let of_a = |derived: &Derived| {
            let draft = derived.drafts.iter().find(|draft| draft.display == "src/a.rs").unwrap();
            (text(&draft.old).map(str::to_owned), text(&draft.new).map(str::to_owned), draft.signature)
        };
        let plain = open(&items, &workers, Who::Everyone, Span::Session);

        // Keeping the first line's change: the old side has it now.
        let kept = HashMap::from([(a.clone(), Override { base: Some("2\n".into()), head: None })]);
        let change = derived(&items, &workers, Who::Everyone, Span::Session, &Settled::default(), &kept);
        assert_eq!((of_a(&change).0.as_deref(), of_a(&change).1.as_deref()), (Some("2\n"), Some("2\n3\n")));
        assert_ne!(of_a(&change).2, of_a(&plain).2);
        // Undo writes the kept text back, not the text before the session.
        assert_eq!(change.changes.iter().find(|change| change.path == a).unwrap().before.as_deref(), Some("2\n"));
        // Everything kept: the file has nothing pending.
        let all = HashMap::from([(a.clone(), Override { base: Some("2\n3\n".into()), head: None })]);
        let change = derived(&items, &workers, Who::Everyone, Span::Session, &Settled::default(), &all);
        assert!(change.drafts.iter().all(|draft| draft.display != "src/a.rs"));

        // Undoing the added line wrote "2\n" over the file after edit 5.
        let undone = HashMap::from([(a.clone(), Override { base: None, head: Some((5, "2\n".into())) })]);
        let change = derived(&items, &workers, Who::Everyone, Span::Session, &Settled::default(), &undone);
        assert_eq!((of_a(&change).0.as_deref(), of_a(&change).1.as_deref()), (Some("0\n"), Some("2\n")));
        // The agent edits it again: its text is the new side.
        let mut more = items.clone();
        more.push(Item::Tool(edit("e5", "src/a.rs", Some("2\n"), "2\nagain\n")));
        let change = derived(&more, &workers, Who::Everyone, Span::Session, &Settled::default(), &undone);
        assert_eq!(of_a(&change).1.as_deref(), Some("2\nagain\n"));
    }

    #[test]
    fn keeping_every_part_of_a_file_settles_its_edits() {
        let (items, workers) = session();
        let a = PathBuf::from("/repo/src/a.rs");
        let plain = open(&items, &workers, Who::Everyone, Span::Session);
        let (mut settled, mut overrides) = (Settled::default(), HashMap::new());
        // A part: the old side moves, nothing settles.
        keep_base(&mut settled, &mut overrides, &plain.changes, &plain.last_edit, a.clone(), "2\n".into());
        assert_eq!((settled.clone(), overrides[&a].base.as_deref()), (Settled::default(), Some("2\n")));
        // The rest: a.rs's edits (its last is 5) are settled, the part's
        // text no longer needed.
        keep_base(&mut settled, &mut overrides, &plain.changes, &plain.last_edit, a.clone(), "2\n3\n".into());
        assert_eq!(settled.files.get(&a), Some(&5));
        assert!(overrides.is_empty());
        // Text the user wrote over the file stays theirs: only the old side
        // moves.
        let mut written = HashMap::from([(a.clone(), Override { base: None, head: Some((5, "2\n3\n".into())) })]);
        let mut none = Settled::default();
        keep_base(&mut none, &mut written, &plain.changes, &plain.last_edit, a.clone(), "2\n3\n".into());
        assert_eq!((none, written[&a].base.as_deref()), (Settled::default(), Some("2\n3\n")));
    }

    #[test]
    fn a_sessions_change_is_cheap_to_derive() {
        // Forty files of about a thousand lines, each edited ten times.
        let body: String = (0..1000).map(|n| format!("    let value_{n} = compute({n});\n")).collect();
        let mut items = vec![user("u1")];
        for round in 0..10 {
            for file in 0..40 {
                let old = format!("{body}// round {round}\n");
                let new = format!("{body}// round {}\n", round + 1);
                items.push(Item::Tool(edit(&format!("e{round}-{file}"), &format!("src/file_{file}.rs"), Some(&old), &new)));
            }
        }
        let started = std::time::Instant::now();
        let change = open(&items, &[], Who::Everyone, Span::Session);
        let took = started.elapsed();
        assert_eq!(change.drafts.len(), 40);
        assert_eq!(change.range, Some(EditRange { first: 1, last: 400, total: 400 }));
        println!("derived 400 edits of 40 files ({} KiB each) in {took:?}", body.len() / 1024);
    }
}
