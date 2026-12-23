//! Change sets: the one model of "what is being compared".
//!
//! A [`ChangeSet`] is an entity a diff view observes. It says what is
//! compared and against what, what can be done to it, and lists the changed
//! files in tree order; it reads both complete texts of a file when asked,
//! off the UI thread, and keeps them per file revision. Where the change
//! came from is the set's business only: an agent's edits (a session, a
//! turn, a range of edits; live), an isolated worker's held change, or git
//! (the working tree, the index, a commit, a branch against its base) all
//! open as this one type, and a view never asks which.
//!
//! How a set changes: a file whose content may have changed gets a new
//! [`ChangeFile::revision`] (its cached texts are dropped) and is named in
//! [`ChangeSetEvent::Files`]; facts that arrive without a change of content
//! (line counts, binary sizes, who is editing) are named in
//! [`ChangeSetEvent::Facts`]. [`ChangeSet::revision`] bumps with each of
//! those, so a view updates the files an event names and nothing else.
//!
//! Line counts and "is it text" come from `dove-diff`, the engine that draws
//! the rows, so a header's `+n −n` is the number of rows under it.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the diff surface opens git changes; an agent's and a held change, and acting on a change, are opened by the entry points that move to it next"
    )
)]
#![cfg_attr(test, allow(dead_code))]

mod agent;
pub(crate) mod edits;
mod facts;
mod git;
mod held;
mod parts;
pub mod sessions;

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use dove_diff::{Diff, DiffOptions};
use dove_git::compare::{self, Content, Reader};
use gpui_kit::{App, Context, EventEmitter, SharedString, Task};

pub use agent::{EditRange, KeepMark};
pub use dove_diff::Generated;
pub use edits::UndoPlan;
// How a view names what to open.
pub use agent::{Span, Who, session_who};
pub(crate) use facts::tree_order;
pub use git::GitCompare;
pub use parts::{Act, Discarded, Part};
pub(crate) use parts::{Onto, PutBackError, Snapshot, apply_working_part, part_patch, put_back, snapshotted, undo_part};

/// A file of a change set. The same file keeps its id for as long as the set
/// lives, whatever happens to its content, and gets it back if it leaves the
/// change and returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(u64);

impl FileId {
    /// An id for tests of what only carries one.
    #[cfg(test)]
    pub(crate) fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// How a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    /// Moved, with how alike the two versions are in percent.
    Renamed {
        similarity: u8,
    },
    /// Still there, as another kind of entry (a file became a link).
    TypeChanged,
    /// Left unmerged by a merge.
    Conflicted,
}

/// What a file's contents are. Sizes are in bytes, `None` for a side
/// without the file or one not read yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Text,
    Binary {
        old_size: Option<u64>,
        new_size: Option<u64>,
    },
    /// A picture, by its extension.
    Image {
        old_size: Option<u64>,
        new_size: Option<u64>,
    },
}

/// Lines added and removed, as `dove-diff` counts them with its default
/// options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCounts {
    pub added: usize,
    pub removed: usize,
}

/// What can be done to a change set, whole or file by file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actions {
    /// An agent's change: [`ChangeSet::keep`], [`ChangeSet::plan_undo`] and
    /// [`ChangeSet::undo`].
    KeepUndo,
    /// Changes on disk: [`ChangeSet::stage`] and [`ChangeSet::discard`].
    StageDiscard,
    /// Staged changes: [`ChangeSet::unstage`].
    Unstage,
    /// History: nothing.
    None,
}

/// How far reading a change has got: `read` of the `known` files have been
/// read and measured (their kind, sizes and line counts are in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub known: usize,
    pub read: usize,
}

/// Whether the list of files is there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    /// The files are not known yet.
    Loading,
    /// The files are listed; [`ChangeSet::progress`] says how many are read.
    Ready,
    /// Reading the change failed. Files listed before stay.
    Failed(SharedString),
}

/// One side of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSide {
    Old,
    New,
}

/// The whole of one side of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SideText {
    /// This side has no such file.
    Absent,
    /// There was a file, and what it held was not recorded (an agent
    /// deleted it without saying what it deleted).
    Unknown,
    Text(Arc<str>),
    /// Not text by `dove-diff`'s rule; [`ChangeSet::load_bytes`] reads it.
    Binary {
        size: u64,
    },
}

/// Both sides of a file at one revision of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTexts {
    /// The [`ChangeFile::revision`] these belong to.
    pub revision: u64,
    pub old: SideText,
    pub new: SideText,
}

/// Why [`ChangeSet::write_text`] or [`ChangeSet::keep_text`] wrote nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The file left the change or has a newer revision than the one shown.
    Stale,
    /// The file on disk no longer holds the text that was shown.
    EditedSince,
    /// This change's new side is not a file on disk (it is history, or the
    /// index), or the change set has no such action.
    Unsupported,
    Failed(SharedString),
}

/// What changed in a [`ChangeSet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeSetEvent {
    /// Files joined the change (`added`), got new content and with it a new
    /// revision (`changed`), or left it (`removed`). [`ChangeSet::files`] is
    /// already the new list.
    Files { added: Vec<FileId>, changed: Vec<FileId>, removed: Vec<FileId> },
    /// Facts about these files came in or changed (kind and sizes, line
    /// counts, the generated hint, agents, who is editing); their texts are
    /// the same. [`ChangeSet::progress`] may have moved.
    Facts(Vec<FileId>),
    /// The texts asked for with [`ChangeSet::load_texts`] are in
    /// [`ChangeSet::texts`], or reading them failed.
    Texts(FileId),
    /// The title, what the change is against, the edit range or the load
    /// state changed.
    Described,
}

/// Where one side of a file is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TextSource {
    /// This side has no such file.
    Missing,
    /// It had one; its text is not known.
    Unknown,
    /// Already in memory (an agent's edit).
    Memory(Arc<str>),
    Blob {
        root: Arc<Path>,
        id: Arc<str>,
    },
    /// The index entry of a path.
    Index {
        root: Arc<Path>,
        path: Arc<str>,
    },
    /// A path in a revision's tree.
    Revision {
        root: Arc<Path>,
        revision: Arc<str>,
        path: Arc<str>,
    },
    /// The file on disk.
    Disk(PathBuf),
}

impl TextSource {
    /// The side's text when reading it takes no I/O.
    fn ready(&self) -> Option<SideText> {
        match self {
            TextSource::Missing => Some(SideText::Absent),
            TextSource::Unknown => Some(SideText::Unknown),
            TextSource::Memory(text) => Some(SideText::Text(text.clone())),
            _ => None,
        }
    }
}

/// A changed file.
#[derive(Clone, Debug)]
pub struct ChangeFile {
    pub id: FileId,
    /// Where the file was, absolute; `None` when the old side has no such
    /// file.
    pub old_path: Option<PathBuf>,
    /// Where the file is, absolute; `None` when it is gone.
    pub new_path: Option<PathBuf>,
    /// Its path under the project (or repository) root, with `/`: the new
    /// path, or the old one for a deleted file.
    pub display: SharedString,
    /// For a rename, where it was, as `display`.
    pub old_display: Option<SharedString>,
    pub status: FileStatus,
    pub kind: FileKind,
    /// Why the file looks generated, when it does: by its name at once, by
    /// its contents once read.
    pub generated: Option<Generated>,
    /// The agents that changed it, by name, in the order they first did.
    pub agents: Vec<Arc<str>>,
    /// The agent whose edit of it is running right now.
    pub editing: Option<Arc<str>>,
    /// Changes whenever either text may have: texts and anything computed
    /// from them belong to one revision.
    pub revision: u64,
    /// `None` until the file is read, and for a file that is not text.
    pub counts: Option<LineCounts>,
    pub(crate) old: TextSource,
    pub(crate) new: TextSource,
    /// The file on disk that is the new side, when it is one: what
    /// [`ChangeSet::write_text`] writes.
    disk: Option<PathBuf>,
    signature: u64,
    /// Read and measured at this revision.
    measured: bool,
}

impl ChangeFile {
    /// The file on disk that is this file's new side, when it is one: a view
    /// may edit that file in place and tell the set with
    /// [`ChangeSet::file_written`]. `None` for history and for the index.
    pub fn disk_path(&self) -> Option<&Path> {
        self.disk.as_deref()
    }
}

/// A file as a source describes it, before it has an id and a revision.
#[derive(Clone, Debug)]
pub(crate) struct FileDraft {
    pub old_path: Option<PathBuf>,
    pub new_path: Option<PathBuf>,
    pub display: String,
    pub old_display: Option<String>,
    pub status: FileStatus,
    pub agents: Vec<Arc<str>>,
    pub editing: Option<Arc<str>>,
    pub old: TextSource,
    pub new: TextSource,
    pub disk: Option<PathBuf>,
    /// Differs whenever either text may differ from the last time.
    pub signature: u64,
}

/// What a source found: how the change is described and its files.
pub(crate) struct Loaded {
    pub title: String,
    pub against: String,
    pub drafts: Vec<FileDraft>,
    /// The files again with their renames paired, when `drafts` was listed
    /// before finding them (that reads every file that could be one end of
    /// a rename, so a change of many added files lists first).
    pub paired: Option<Box<dyn FnOnce() -> anyhow::Result<Vec<FileDraft>> + Send>>,
}

/// Which files an update of the table touched.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Delta {
    pub added: Vec<FileId>,
    pub changed: Vec<FileId>,
    pub facts: Vec<FileId>,
    pub removed: Vec<FileId>,
}

impl Delta {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.facts.is_empty() && self.removed.is_empty()
    }
}

fn initial_kind(display: &str) -> FileKind {
    if facts::is_image(display) { FileKind::Image { old_size: None, new_size: None } } else { FileKind::Text }
}

/// The files of a change set in tree order, with the ids and revisions that
/// outlive each update.
#[derive(Debug, Default)]
pub(crate) struct FileTable {
    files: Vec<ChangeFile>,
    /// Every id ever given, by display path.
    ids: HashMap<String, FileId>,
    /// Where each file is in `files`.
    places: HashMap<FileId, usize>,
    /// The last revision given; revisions are unique across the table, so a
    /// file that leaves and returns never repeats one.
    last_revision: u64,
}

impl FileTable {
    pub fn files(&self) -> &[ChangeFile] {
        &self.files
    }

    pub fn file(&self, id: FileId) -> Option<&ChangeFile> {
        self.files.get(*self.places.get(&id)?)
    }

    fn file_mut(&mut self, id: FileId) -> Option<&mut ChangeFile> {
        self.files.get_mut(*self.places.get(&id)?)
    }

    /// Make the table hold `drafts`: files keep their ids, and their
    /// revision and what was measured while their signature is the same.
    pub fn apply(&mut self, mut drafts: Vec<FileDraft>) -> Delta {
        drafts.sort_by(|a, b| facts::tree_order(&a.display, &b.display));
        drafts.dedup_by(|later, earlier| later.display == earlier.display);
        let mut before: HashMap<FileId, ChangeFile> = std::mem::take(&mut self.files).into_iter().map(|file| (file.id, file)).collect();
        let mut delta = Delta::default();
        for draft in drafts {
            let id = match self.ids.get(&draft.display) {
                Some(id) => *id,
                None => {
                    let id = FileId(self.ids.len() as u64 + 1);
                    self.ids.insert(draft.display.clone(), id);
                    id
                }
            };
            let existing = before.remove(&id);
            let was_there = existing.is_some();
            let kept = existing.filter(|file| file.signature == draft.signature && file.status == draft.status);
            let old_display = draft.old_display.map(SharedString::from);
            let file = match kept {
                Some(file) => {
                    if file.agents != draft.agents
                        || file.editing != draft.editing
                        || file.old_path != draft.old_path
                        || file.new_path != draft.new_path
                        || file.old_display != old_display
                    {
                        delta.facts.push(id);
                    }
                    ChangeFile {
                        old_path: draft.old_path,
                        new_path: draft.new_path,
                        old_display,
                        agents: draft.agents,
                        editing: draft.editing,
                        old: draft.old,
                        new: draft.new,
                        disk: draft.disk,
                        ..file
                    }
                }
                None => {
                    if was_there {
                        delta.changed.push(id);
                    } else {
                        delta.added.push(id);
                    }
                    self.last_revision += 1;
                    ChangeFile {
                        id,
                        old_path: draft.old_path,
                        new_path: draft.new_path,
                        kind: initial_kind(&draft.display),
                        generated: dove_diff::generated(&draft.display, ""),
                        display: draft.display.into(),
                        old_display,
                        status: draft.status,
                        agents: draft.agents,
                        editing: draft.editing,
                        revision: self.last_revision,
                        counts: None,
                        old: draft.old,
                        new: draft.new,
                        disk: draft.disk,
                        signature: draft.signature,
                        measured: false,
                    }
                }
            };
            self.files.push(file);
        }
        delta.removed = before.into_keys().collect();
        delta.removed.sort();
        self.places = self.files.iter().enumerate().map(|(place, file)| (file.id, place)).collect();
        delta
    }
}

/// How many open repositories a change set keeps between reads.
const POOLED_READERS: usize = 8;

/// The repositories a change set keeps open between its reads. Opening a
/// repository is cheap, but its first read loads the pack indexes of its
/// object database: when every file's read opened its own, the files of a
/// change in a large repository took hundreds of milliseconds to appear.
#[derive(Clone, Default)]
struct ReaderPool(Arc<Mutex<Vec<(Arc<Path>, Reader)>>>);

/// The repositories one reading job uses, by root: taken from the pool,
/// opened when it has none free, and given back when the job ends.
#[derive(Default)]
struct Readers {
    open: HashMap<Arc<Path>, Reader>,
    pool: ReaderPool,
}

impl Readers {
    fn from(pool: &ReaderPool) -> Self {
        Self { open: HashMap::new(), pool: pool.clone() }
    }

    fn of(&mut self, root: &Arc<Path>) -> Result<&Reader, String> {
        if !self.open.contains_key(root) {
            let pooled = {
                let mut free = self.pool.0.lock().unwrap_or_else(PoisonError::into_inner);
                free.iter().position(|(pooled, _)| pooled == root).map(|at| free.swap_remove(at).1)
            };
            let reader = match pooled {
                Some(reader) => reader,
                None => Reader::open(root).map_err(|err| format!("{err:#}"))?,
            };
            self.open.insert(root.clone(), reader);
        }
        Ok(&self.open[root])
    }
}

impl Drop for Readers {
    fn drop(&mut self) {
        let mut free = self.pool.0.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in self.open.drain() {
            if free.len() < POOLED_READERS {
                free.push(entry);
            }
        }
    }
}

/// The bytes `source` names; `None` when that side has no file (or its
/// contents are unknown).
fn read_bytes(source: &TextSource, readers: &mut Readers) -> Result<Option<Vec<u8>>, String> {
    let git = |result: anyhow::Result<Option<Vec<u8>>>| result.map_err(|err| format!("{err:#}"));
    match source {
        TextSource::Missing | TextSource::Unknown => Ok(None),
        TextSource::Memory(text) => Ok(Some(text.as_bytes().to_vec())),
        TextSource::Blob { root, id } => git(readers.of(root)?.blob(id).map(Some)),
        TextSource::Index { root, path } => git(readers.of(root)?.index(path)),
        TextSource::Revision { root, revision, path } => git(readers.of(root)?.revision(revision, path)),
        TextSource::Disk(path) => match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("{}: {err}", path.display())),
        },
    }
}

/// The whole of the side `source` names.
fn read_side(source: &TextSource, readers: &mut Readers) -> Result<SideText, String> {
    if let Some(side) = source.ready() {
        return Ok(side);
    }
    let git = |result: anyhow::Result<Option<Content>>| result.map_err(|err| format!("{err:#}"));
    let content = match source {
        // A large binary file on disk or in git is not copied whole to learn that.
        TextSource::Disk(path) => match compare::file_content(path) {
            Ok(content) => Some(content),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(format!("{}: {err}", path.display())),
        },
        TextSource::Blob { root, id } => git(readers.of(root)?.blob_content(id).map(Some))?,
        TextSource::Index { root, path } => git(readers.of(root)?.index_content(path))?,
        TextSource::Revision { root, revision, path } => git(readers.of(root)?.revision_content(revision, path))?,
        _ => read_bytes(source, readers)?.map(Content::from_bytes),
    };
    Ok(match content {
        None => SideText::Absent,
        Some(Content::Text(text)) => SideText::Text(text.into()),
        Some(Content::Binary { size }) => SideText::Binary { size },
    })
}

/// A file to read and measure.
struct MeasureJob {
    id: FileId,
    revision: u64,
    display: SharedString,
    old: TextSource,
    new: TextSource,
}

/// What reading both sides of a file found.
struct Measured {
    id: FileId,
    revision: u64,
    kind: FileKind,
    counts: Option<LineCounts>,
    generated: Option<Generated>,
}

/// Read both sides of a file and take its measure: whether it is text, how
/// big each side is, how many lines the diff adds and removes, and whether
/// it reads as generated. A side that cannot be read leaves the counts out;
/// the error itself surfaces when a view asks for the texts.
fn measure(job: &MeasureJob, readers: &mut Readers) -> Measured {
    let old = read_side(&job.old, readers);
    let new = read_side(&job.new, readers);
    let size = |side: &Result<SideText, String>| match side {
        Ok(SideText::Text(text)) => Some(text.len() as u64),
        Ok(SideText::Binary { size }) => Some(*size),
        _ => None,
    };
    let (old_size, new_size) = (size(&old), size(&new));
    let binary = matches!(old, Ok(SideText::Binary { .. })) || matches!(new, Ok(SideText::Binary { .. }));
    let text = |side: &Result<SideText, String>| match side {
        Ok(SideText::Text(text)) => Some(text.clone()),
        Ok(SideText::Absent) => Some(Arc::<str>::from("")),
        _ => None,
    };
    let counts = match (text(&old), text(&new)) {
        (Some(old), Some(new)) => {
            let options = DiffOptions { deadline: Some(Instant::now() + Duration::from_millis(250)), ..DiffOptions::default() };
            let summary = Diff::counts(&old, &new, &options);
            Some(LineCounts { added: summary.added, removed: summary.removed })
        }
        _ => None,
    };
    let shown = match (&new, &old) {
        (Ok(SideText::Text(text)), _) | (_, Ok(SideText::Text(text))) => &**text,
        _ => "",
    };
    let kind = if facts::is_image(&job.display) {
        FileKind::Image { old_size, new_size }
    } else if binary {
        FileKind::Binary { old_size, new_size }
    } else {
        FileKind::Text
    };
    Measured { id: job.id, revision: job.revision, kind, counts, generated: dove_diff::generated(&job.display, shown) }
}

type TextResult = Result<FileTexts, SharedString>;

/// The texts of one file revision: on their way, or in.
struct TextEntry {
    revision: u64,
    state: TextState,
}

enum TextState {
    Loading {
        /// Everyone who asked while the read was running.
        waiters: Vec<smol::channel::Sender<TextResult>>,
        _read: Task<()>,
    },
    Ready(TextResult),
}

const GONE: &str = "That file is no longer part of the change.";
const SUPERSEDED: &str = "The file changed while it was being read.";

/// Where a change set's files come from.
enum Origin {
    Agent(agent::AgentOrigin),
    Git(git::GitOrigin),
    Held(held::HeldOrigin),
}

/// What is being compared: see the module documentation.
pub struct ChangeSet {
    title: SharedString,
    against: SharedString,
    range: Option<EditRange>,
    actions: Actions,
    revision: u64,
    state: LoadState,
    table: FileTable,
    texts: HashMap<FileId, TextEntry>,
    origin: Origin,
    /// Reading the list of files (git and held changes).
    loading: Option<Task<()>>,
    /// Reading and measuring the files not measured yet.
    measuring: Option<Task<()>>,
    /// Repositories kept open between reads.
    readers: ReaderPool,
    /// What Discard and Undo threw away, oldest first, to put back.
    discarded: Vec<Discarded>,
}

impl EventEmitter<ChangeSetEvent> for ChangeSet {}

impl ChangeSet {
    fn new(origin: Origin, actions: Actions, state: LoadState, title: String, against: String) -> Self {
        Self {
            title: title.into(),
            against: against.into(),
            range: None,
            actions,
            revision: 0,
            state,
            table: FileTable::default(),
            texts: HashMap::new(),
            origin,
            loading: None,
            measuring: None,
            readers: ReaderPool::default(),
            discarded: Vec::new(),
        }
    }

    /// What is compared, for display: "Worker's change", "Working tree",
    /// "a1b2c3d Fix the gutter".
    pub fn title(&self) -> &SharedString {
        &self.title
    }

    /// What it is compared against, to follow "against": "the files before
    /// edit 1", "the index", "its parent 9f8e7d6".
    pub fn against(&self) -> &SharedString {
        &self.against
    }

    /// The edits shown and how many there are, for an agent's change with
    /// at least one edit; `None` for every other source.
    pub fn range(&self) -> Option<EditRange> {
        self.range
    }

    pub fn actions(&self) -> Actions {
        self.actions
    }

    /// Bumps on every change to the files or their facts, and to how the
    /// set is described. Loaded texts do not bump it: they belong to a file
    /// revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn state(&self) -> &LoadState {
        &self.state
    }

    pub fn progress(&self) -> Progress {
        Progress { known: self.table.files.len(), read: self.table.files.iter().filter(|file| file.measured).count() }
    }

    /// The changed files in tree order.
    pub fn files(&self) -> &[ChangeFile] {
        self.table.files()
    }

    pub fn file(&self, id: FileId) -> Option<&ChangeFile> {
        self.table.file(id)
    }

    /// Lines added and removed over the files read so far.
    pub fn counts(&self) -> LineCounts {
        self.table.files.iter().filter_map(|file| file.counts).fold(LineCounts { added: 0, removed: 0 }, |total, counts| LineCounts {
            added: total.added + counts.added,
            removed: total.removed + counts.removed,
        })
    }

    /// Read the change again: an agent's from its transcript, the others
    /// from git and the disk. Files whose content is the same keep their
    /// revision and their texts. An agent's change follows its session by
    /// itself; git changes are read again after this set's own actions and
    /// otherwise when asked here.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match &self.origin {
            Origin::Agent(_) => self.follow_agent(true, cx),
            Origin::Git(_) | Origin::Held(_) => self.reload(cx),
        }
    }

    /// Read the list of files off the UI thread.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let job: Box<dyn FnOnce() -> anyhow::Result<Loaded> + Send> = match &self.origin {
            Origin::Git(origin) => origin.job(),
            Origin::Held(origin) => match origin.job() {
                Some(job) => job,
                None => return,
            },
            Origin::Agent(_) => return,
        };
        let read = cx.background_executor().spawn(async move { job().map_err(|err| format!("{err:#}")) });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let paired = this.update(cx, |this, cx| match result {
                Ok(loaded) => {
                    this.describe(loaded.title, loaded.against, None, LoadState::Ready, cx);
                    this.set_files(loaded.drafts, cx);
                    loaded.paired
                }
                Err(message) => {
                    let (title, against) = (this.title.to_string(), this.against.to_string());
                    this.describe(title, against, None, LoadState::Failed(message.into()), cx);
                    None
                }
            });
            // Renames found after the list was shown: the two ends of each
            // become one file. A failure here leaves the list as it is.
            if let Ok(Some(paired)) = paired
                && let Ok(drafts) = cx.background_executor().spawn(async move { paired() }).await
            {
                let _ = this.update(cx, |this, cx| this.set_files(drafts, cx));
            }
            let _ = this.update(cx, |this, _| this.loading = None);
        }));
    }

    /// Set how the change is described, telling observers when it differs.
    fn describe(&mut self, title: String, against: String, range: Option<EditRange>, state: LoadState, cx: &mut Context<Self>) {
        if *self.title == *title && *self.against == *against && self.range == range && self.state == state {
            return;
        }
        self.title = title.into();
        self.against = against.into();
        self.range = range;
        self.state = state;
        self.revision += 1;
        cx.emit(ChangeSetEvent::Described);
        cx.notify();
    }

    /// Make the set hold `drafts` and tell observers which files that
    /// touched; the ones not read yet are then read and measured.
    fn set_files(&mut self, drafts: Vec<FileDraft>, cx: &mut Context<Self>) {
        let delta = self.table.apply(drafts);
        for id in delta.changed.iter().chain(&delta.removed) {
            self.texts.remove(id);
        }
        // A pass already reading files goes on unless there are new ones
        // for it: a refresh that finds nothing new costs it nothing.
        let unread = !(delta.added.is_empty() && delta.changed.is_empty());
        if !delta.is_empty() {
            self.revision += 1;
            let Delta { added, changed, facts, removed } = delta;
            if !(added.is_empty() && changed.is_empty() && removed.is_empty()) {
                cx.emit(ChangeSetEvent::Files { added, changed, removed });
            }
            if !facts.is_empty() {
                cx.emit(ChangeSetEvent::Facts(facts));
            }
            cx.notify();
        }
        if unread || self.measuring.is_none() {
            self.measure(cx);
        }
    }

    /// Read and measure every file not measured at its revision, off the UI
    /// thread, reporting them as they come.
    fn measure(&mut self, cx: &mut Context<Self>) {
        let jobs: Vec<MeasureJob> = self
            .table
            .files
            .iter()
            .filter(|file| !file.measured)
            .map(|file| MeasureJob {
                id: file.id,
                revision: file.revision,
                display: file.display.clone(),
                old: file.old.clone(),
                new: file.new.clone(),
            })
            .collect();
        if jobs.is_empty() {
            self.measuring = None;
            return;
        }
        let (results, measured) = smol::channel::unbounded();
        let pool = self.readers.clone();
        let work = cx.background_executor().spawn(async move {
            let mut readers = Readers::from(&pool);
            for job in jobs {
                // Nobody is listening once the set is gone or has started over.
                if results.try_send(measure(&job, &mut readers)).is_err() {
                    break;
                }
            }
        });
        self.measuring = Some(cx.spawn(async move |this, cx| {
            let _work = work;
            while let Ok(first) = measured.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = measured.try_recv() {
                    batch.push(next);
                }
                if this.update(cx, |this, cx| this.apply_measures(batch, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, _| this.measuring = None);
        }));
    }

    fn apply_measures(&mut self, batch: Vec<Measured>, cx: &mut Context<Self>) {
        let mut ids = Vec::with_capacity(batch.len());
        for measured in batch {
            let Some(file) = self.table.file_mut(measured.id) else {
                continue;
            };
            if file.revision != measured.revision {
                continue;
            }
            file.kind = measured.kind;
            file.counts = measured.counts;
            file.generated = measured.generated;
            file.measured = true;
            ids.push(measured.id);
        }
        if ids.is_empty() {
            return;
        }
        self.revision += 1;
        cx.emit(ChangeSetEvent::Facts(ids));
        cx.notify();
    }

    /// Both texts of `id` at its current revision, when they have been read.
    pub fn texts(&self, id: FileId) -> Option<&FileTexts> {
        let revision = self.table.file(id)?.revision;
        match self.texts.get(&id) {
            Some(TextEntry { revision: read, state: TextState::Ready(Ok(texts)) }) if *read == revision => Some(texts),
            _ => None,
        }
    }

    /// Both texts of `id` at its current revision. They are read once, off
    /// the UI thread (texts already in memory need no read), and kept until
    /// the file's revision changes or [`Self::forget_texts`]: asking again,
    /// or while a read is running, costs nothing more. A failed read is kept
    /// too; forget it to try again. [`ChangeSetEvent::Texts`] is emitted when
    /// a read ends.
    pub fn load_texts(&mut self, id: FileId, cx: &mut Context<Self>) -> Task<TextResult> {
        let Some(file) = self.table.file(id) else {
            return Task::ready(Err(GONE.into()));
        };
        let revision = file.revision;
        if let Some(entry) = self.texts.get_mut(&id)
            && entry.revision == revision
        {
            match &mut entry.state {
                TextState::Ready(result) => return Task::ready(result.clone()),
                TextState::Loading { waiters, .. } => {
                    let (answer, answered) = smol::channel::bounded(1);
                    waiters.push(answer);
                    return cx.background_executor().spawn(async move { answered.recv().await.unwrap_or_else(|_| Err(SUPERSEDED.into())) });
                }
            }
        }
        let (old, new) = (file.old.clone(), file.new.clone());
        if let (Some(old), Some(new)) = (old.ready(), new.ready()) {
            let result = Ok(FileTexts { revision, old, new });
            self.texts.insert(id, TextEntry { revision, state: TextState::Ready(result.clone()) });
            return Task::ready(result);
        }
        // The two sides are read at the same time: a large file's text is
        // most of what opening it costs.
        let (old_pool, new_pool) = (self.readers.clone(), self.readers.clone());
        let old_read = cx.background_executor().spawn(async move { read_side(&old, &mut Readers::from(&old_pool)) });
        let read = cx.background_executor().spawn(async move {
            let new = read_side(&new, &mut Readers::from(&new_pool));
            Ok(FileTexts { revision, old: old_read.await?, new: new? })
        });
        let (answer, answered) = smol::channel::bounded(1);
        let reading = cx.spawn(async move |this, cx| {
            let result: Result<FileTexts, String> = read.await;
            let _ = this.update(cx, |this, cx| this.texts_read(id, revision, result.map_err(SharedString::from), cx));
        });
        self.texts.insert(id, TextEntry { revision, state: TextState::Loading { waiters: vec![answer], _read: reading } });
        cx.background_executor().spawn(async move { answered.recv().await.unwrap_or_else(|_| Err(SUPERSEDED.into())) })
    }

    fn texts_read(&mut self, id: FileId, revision: u64, result: TextResult, cx: &mut Context<Self>) {
        let Some(entry) = self.texts.get_mut(&id).filter(|entry| entry.revision == revision) else {
            return;
        };
        if let TextState::Loading { waiters, .. } = std::mem::replace(&mut entry.state, TextState::Ready(result.clone())) {
            for waiter in waiters {
                let _ = waiter.try_send(result.clone());
            }
        }
        cx.emit(ChangeSetEvent::Texts(id));
        cx.notify();
    }

    /// Drop the texts kept for `id` (a file scrolled far away, or a failed
    /// read to try again).
    pub fn forget_texts(&mut self, id: FileId) {
        self.texts.remove(&id);
    }

    /// The bytes of one side of `id`, for a picture or any other binary
    /// file; `None` when that side has no file. Read off the UI thread and
    /// not kept.
    pub fn load_bytes(&self, id: FileId, side: FileSide, cx: &App) -> Task<Result<Option<Arc<[u8]>>, SharedString>> {
        let Some(file) = self.table.file(id) else {
            return Task::ready(Err(GONE.into()));
        };
        let source = match side {
            FileSide::Old => file.old.clone(),
            FileSide::New => file.new.clone(),
        };
        let pool = self.readers.clone();
        cx.background_executor().spawn(async move {
            read_bytes(&source, &mut Readers::from(&pool)).map(|bytes| bytes.map(Arc::from)).map_err(SharedString::from)
        })
    }

    /// Run `work` off the UI thread, then read the change again. Like every
    /// action's task, the returned one must be awaited or detached: dropping
    /// it abandons the work.
    fn act(
        &mut self,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| this.refresh(cx));
            result.map_err(SharedString::from)
        })
    }

    /// Plan the undo of the whole change (`None`) or of one file, against
    /// the files as they are on disk now: the same check the Changes card
    /// makes. A plan that is not [`UndoPlan::is_clean`] names files edited
    /// since the agent's edit (undoing drops those edits too) or whose
    /// earlier text is unknown (they are left alone); ask before
    /// [`Self::undo`]. A held change has nothing to check.
    pub fn plan_undo(&self, file: Option<FileId>, cx: &App) -> Task<Result<UndoPlan, SharedString>> {
        match &self.origin {
            Origin::Agent(origin) => {
                let Some(files) = origin.pending(file.map(|id| self.table.file(id))) else {
                    return Task::ready(Err(GONE.into()));
                };
                cx.background_executor().spawn(async move { Ok(edits::undo_plan(&files, |path| fs::read_to_string(path).ok())) })
            }
            Origin::Held(_) => Task::ready(Ok(UndoPlan::default())),
            Origin::Git(_) => Task::ready(Err("Only an agent's change can be undone.".into())),
        }
    }

    /// Undo the whole change (`None`) or one file, as planned: an agent's
    /// files go back to their text before the change; a held change is
    /// thrown away with its copy (one file of it goes back to what the
    /// worker started from). The files then leave the change.
    pub fn undo(&mut self, file: Option<FileId>, plan: UndoPlan, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        match &self.origin {
            Origin::Agent(_) => self.undo_agent(file, plan, cx),
            Origin::Held(_) => self.undo_held(file, cx),
            Origin::Git(_) => Task::ready(Err("Only an agent's change can be undone.".into())),
        }
    }

    /// Keep the whole change (`None`) or one file. An agent's kept files
    /// leave the pending change, and edits that come after show against
    /// what was kept; a held change is merged into the tree it waits for
    /// (it merges whole, not file by file).
    pub fn keep(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        match &self.origin {
            Origin::Agent(_) => Task::ready(self.keep_agent(file, cx)),
            Origin::Held(_) => self.keep_held(file, cx),
            Origin::Git(_) => Task::ready(Err("Only an agent's change can be kept.".into())),
        }
    }

    /// The seam for acting on part of a file: write `text` as the new side
    /// of `id`, when the file on disk still holds what was shown at
    /// `revision` (line endings aside). The caller composes `text` from the
    /// texts of that revision ("undo this change", "discard these lines");
    /// the file then shows against the same old side.
    pub fn write_text(&mut self, id: FileId, revision: u64, text: String, cx: &mut Context<Self>) -> Task<Result<(), WriteError>> {
        let Some(file) = self.table.file(id).filter(|file| file.revision == revision) else {
            return Task::ready(Err(WriteError::Stale));
        };
        let Some(path) = file.disk.clone() else {
            return Task::ready(Err(WriteError::Unsupported));
        };
        let shown = self.load_texts(id, cx);
        cx.spawn(async move |this, cx| {
            let shown = shown.await.map_err(WriteError::Failed)?;
            let written =
                cx.background_executor().spawn(async move { write_checked(&path, &shown.new, &text).map(|()| (path, text)) }).await;
            let (path, text) = written?;
            let _ = this.update(cx, |this, cx| match &this.origin {
                Origin::Agent(_) => this.agent_wrote(path, text, cx),
                Origin::Git(_) | Origin::Held(_) => this.reload(cx),
            });
            Ok(())
        })
    }

    /// A view wrote `text` as the new side of `id` (the file was edited in
    /// place): the file shows that text against the same old side. A git
    /// change is read again; an agent's shows `text` until the agent edits
    /// the file again.
    pub fn file_written(&mut self, id: FileId, text: String, cx: &mut Context<Self>) {
        let Some(path) = self.table.file(id).and_then(|file| file.disk.clone()) else {
            return;
        };
        match &self.origin {
            Origin::Agent(_) => self.agent_wrote(path, text, cx),
            Origin::Git(_) | Origin::Held(_) => self.reload(cx),
        }
    }

    /// The other half of that seam, for an agent's change: take `text` as
    /// the old side of `id` from now on ("keep this change": the kept lines
    /// stop being part of the pending change). Nothing is written.
    pub fn keep_text(&mut self, id: FileId, revision: u64, text: String, cx: &mut Context<Self>) -> Result<(), WriteError> {
        let Some(file) = self.table.file(id).filter(|file| file.revision == revision) else {
            return Err(WriteError::Stale);
        };
        let Some(path) = file.new_path.clone().or_else(|| file.old_path.clone()) else {
            return Err(WriteError::Stale);
        };
        if !matches!(self.origin, Origin::Agent(_)) {
            return Err(WriteError::Unsupported);
        }
        self.agent_kept_text(path, text, cx);
        Ok(())
    }
}

/// Write `text` to `path` when the file still holds `shown`.
fn write_checked(path: &Path, shown: &SideText, text: &str) -> Result<(), WriteError> {
    let failed = |err: io::Error| WriteError::Failed(format!("{}: {err}", path.display()).into());
    let now = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(failed(err)),
    };
    let untouched = match (shown, &now) {
        (SideText::Absent, None) => true,
        (SideText::Text(shown), Some(now)) => std::str::from_utf8(now).is_ok_and(|now| edits::same_text(now, shown)),
        _ => false,
    };
    if !untouched {
        return Err(WriteError::EditedSince);
    }
    path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(path, text)).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn draft(display: &str, status: FileStatus, signature: u64) -> FileDraft {
        FileDraft {
            old_path: (status != FileStatus::Added).then(|| PathBuf::from("/repo").join(display)),
            new_path: (status != FileStatus::Deleted).then(|| PathBuf::from("/repo").join(display)),
            display: display.into(),
            old_display: None,
            status,
            agents: Vec::new(),
            editing: None,
            old: TextSource::Missing,
            new: TextSource::Missing,
            disk: None,
            signature,
        }
    }

    fn shown(table: &FileTable) -> Vec<(&str, u64)> {
        table.files().iter().map(|file| (&*file.display, file.revision)).collect()
    }

    #[test]
    fn files_keep_their_ids_and_only_changed_content_gets_a_new_revision() {
        let mut table = FileTable::default();
        let delta = table.apply(vec![
            draft("src/b.rs", FileStatus::Modified, 1),
            draft("Cargo.toml", FileStatus::Modified, 2),
            draft("src/a.rs", FileStatus::Added, 3),
        ]);
        // Tree order: the folder first.
        assert_eq!(shown(&table), [("src/a.rs", 1), ("src/b.rs", 2), ("Cargo.toml", 3)]);
        let id = |table: &FileTable, path: &str| table.files().iter().find(|file| &*file.display == path).unwrap().id;
        let (a, b, cargo) = (id(&table, "src/a.rs"), id(&table, "src/b.rs"), id(&table, "Cargo.toml"));
        assert_eq!(delta, Delta { added: vec![a, b, cargo], ..Delta::default() });

        // b's content changed, a gained an editor, Cargo.toml left, c came.
        let mut a_again = draft("src/a.rs", FileStatus::Added, 3);
        a_again.editing = Some("Worker".into());
        let delta = table.apply(vec![a_again, draft("src/b.rs", FileStatus::Modified, 10), draft("src/c.rs", FileStatus::Added, 4)]);
        let c = id(&table, "src/c.rs");
        assert_eq!(delta, Delta { added: vec![c], changed: vec![b], facts: vec![a], removed: vec![cargo] });
        assert_eq!(shown(&table), [("src/a.rs", 1), ("src/b.rs", 4), ("src/c.rs", 5)]);
        assert_eq!(id(&table, "src/b.rs"), b);
        assert_eq!(table.file(a).unwrap().editing.as_deref(), Some("Worker"));

        // Nothing changed: nothing is reported.
        let mut a_again = draft("src/a.rs", FileStatus::Added, 3);
        a_again.editing = Some("Worker".into());
        let delta = table.apply(vec![a_again, draft("src/b.rs", FileStatus::Modified, 10), draft("src/c.rs", FileStatus::Added, 4)]);
        assert!(delta.is_empty());

        // A file that returns has its old id and a revision never used.
        let delta = table.apply(vec![draft("Cargo.toml", FileStatus::Modified, 2)]);
        assert_eq!(delta, Delta { added: vec![cargo], removed: vec![a, b, c], ..Delta::default() });
        assert_eq!(shown(&table), [("Cargo.toml", 6)]);
    }

    #[test]
    fn a_change_of_status_is_a_change_of_content() {
        let mut table = FileTable::default();
        table.apply(vec![draft("a.rs", FileStatus::Modified, 1)]);
        let id = table.files()[0].id;
        table.file_mut(id).unwrap().measured = true;
        table.file_mut(id).unwrap().counts = Some(LineCounts { added: 1, removed: 0 });
        let delta = table.apply(vec![draft("a.rs", FileStatus::Deleted, 1)]);
        assert_eq!(delta.changed, vec![id]);
        let file = table.file(id).unwrap();
        assert_eq!((file.revision, file.counts, file.measured), (2, None, false));
    }

    #[test]
    fn a_file_is_measured_with_the_diffs_own_counts() {
        let job =
            |display: &str, old: TextSource, new: TextSource| MeasureJob { id: FileId(1), revision: 1, display: display.into(), old, new };
        let memory = |text: &str| TextSource::Memory(text.into());
        let mut readers = Readers::default();

        let measured = measure(&job("src/a.rs", memory("one\ntwo\nthree\n"), memory("one\n2\nthree\nfour\n")), &mut readers);
        assert_eq!(measured.kind, FileKind::Text);
        assert_eq!(measured.counts, Some(LineCounts { added: 2, removed: 1 }));
        assert_eq!(measured.generated, None);

        // A created file adds every line; a lockfile is generated by name.
        let measured = measure(&job("Cargo.lock", TextSource::Missing, memory("a\nb\n")), &mut readers);
        assert_eq!(measured.counts, Some(LineCounts { added: 2, removed: 0 }));
        assert_eq!(measured.generated, Some(Generated::Lockfile));

        // Generated by what it says inside.
        let measured =
            measure(&job("src/bindings.rs", memory("// @generated\nfn a() {}\n"), memory("// @generated\nfn b() {}\n")), &mut readers);
        assert_eq!(measured.generated, Some(Generated::Marker));

        // What was deleted is unknown: so are the counts.
        let measured = measure(&job("gone.rs", TextSource::Unknown, TextSource::Missing), &mut readers);
        assert_eq!(measured.counts, None);

        // Binary and picture files on disk are sized, not counted.
        let dir = std::env::temp_dir().join(format!("dove-changes-measure-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("data.bin"), [0u8, 1, 2]).unwrap();
        fs::write(dir.join("logo.png"), [0x89u8, b'P', b'N', b'G', 0, 0]).unwrap();
        let measured = measure(&job("data.bin", TextSource::Missing, TextSource::Disk(dir.join("data.bin"))), &mut readers);
        assert_eq!(measured.kind, FileKind::Binary { old_size: None, new_size: Some(3) });
        assert_eq!(measured.counts, None);
        let measured =
            measure(&job("logo.png", TextSource::Disk(dir.join("missing.png")), TextSource::Disk(dir.join("logo.png"))), &mut readers);
        assert_eq!(measured.kind, FileKind::Image { old_size: None, new_size: Some(6) });
        assert_eq!(read_side(&TextSource::Disk(dir.join("missing.png")), &mut readers), Ok(SideText::Absent));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_goes_through_only_while_the_file_holds_what_was_shown() {
        let dir = std::env::temp_dir().join(format!("dove-changes-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.rs");
        fs::write(&path, "one\r\ntwo\r\n").unwrap();
        // Line endings aside, the file is what was shown.
        assert_eq!(write_checked(&path, &SideText::Text("one\ntwo\n".into()), "one\n"), Ok(()));
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
        // It has since changed.
        assert_eq!(write_checked(&path, &SideText::Text("one\ntwo\n".into()), "x\n"), Err(WriteError::EditedSince));
        assert_eq!(write_checked(&path, &SideText::Absent, "x\n"), Err(WriteError::EditedSince));
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\n");
        // A file shown as gone is written when it is still gone.
        let new = dir.join("deep/new.rs");
        assert_eq!(write_checked(&new, &SideText::Absent, "new\n"), Ok(()));
        assert_eq!(fs::read_to_string(&new).unwrap(), "new\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
