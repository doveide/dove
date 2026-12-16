//! What Dove learns about a binary, and reviewing it.
//!
//! Everything an agent or the user states about a binary (names, comments,
//! types, bookmarks) is one of Zword's saved annotations (`annotate`,
//! `annotations`): an entry with who stated it, the writer's label, when,
//! and the revision that saved it. [`Learn`], one per project (per
//! [`BinarySession`]), reads them for every open binary and every binary a
//! task of the project wrote to, and works out:
//!
//! - **attribution**: an entry is a task's when the reply of one of the
//!   task's writing calls saved its revision, or when its author is the
//!   task's session ID ([`tasks`]);
//! - **state**: a task's change waits for you until you keep it (it goes in
//!   the notes file, [`notes`]) or undo it (the value before is written
//!   back through Zword, or the entry removed);
//! - **marks** for the views: per function, whether an agent changed it
//!   and you haven't decided, whether it holds a bookmark, whether you
//!   renamed it, its name before; per C token, the name an agent gave; per
//!   function, the hunk the C view's bar offers to Undo or Keep (Ctrl Y,
//!   [`KeepHere`]);
//! - the review of a task's changes to a binary (Changes, E1), and the
//!   bookmarks (Ctrl D adds one, Ctrl Shift D lists them: [`bookmarks`]).
//!
//! The notes file lives where Settings › Binary analysis › "Where Dove
//! keeps what it learns" says: in the project's `.dove/binary`, or in
//! Dove's own folder. It is imported into Zword when a binary opens.

pub mod bookmarks;
pub mod model;
pub mod notes;
pub mod tasks;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

use dove_agents::ItemId;
use dove_binary::{
    Client, Engine,
    wire::{
        self, BinaryRef,
        annotations::{self as annotations_wire, By, Entry, Written},
        calls::{CallDirection, CallPage},
        references::{XrefKind, XrefPage, XrefTarget},
        settle::{Settled, settle},
    },
};
use gpui_kit::*;
use serde_json::{Value, json};

use model::{Change, Facts};
pub use model::{ChangeKey, Hunk, Renamed, Row, Section, State, Token};
use notes::Notes;

use crate::{
    agents::AgentStore,
    binary::session::{BinaryKey, BinarySession, SessionEvent},
    kit::Role,
};

actions!(
    binary,
    [
        /// Keep the agent's changes in the function at the caret (Ctrl Y).
        KeepHere,
        /// Undo the agent's changes in the function at the caret.
        UndoHere,
        /// Bookmark the address at the caret, or remove its bookmark
        /// (Ctrl D).
        ToggleBookmark,
    ]
);

/// Pages of `annotations` read per binary: 16k entries.
const MAX_PAGES: usize = 64;
/// How long after a task's transcript moves its writes are read again.
const SCAN_DELAY: Duration = Duration::from_millis(400);
/// Times a call the engine is preparing for is repeated.
const MAX_AGAIN: usize = 40;
/// The writer label of what Dove itself writes for you (undo, bookmarks).
const AUTHOR: &str = "dove";

/// A binary a task changed, as the Changes view lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskBinary {
    pub binary_id: String,
    /// "notepad.exe".
    pub name: SharedString,
    /// Its folder in the project ("samples"), empty outside it.
    pub folder: SharedString,
    pub path: Option<PathBuf>,
    /// Changes waiting for you.
    pub pending: usize,
}

/// One task's changes to one binary, as the review shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct Review {
    pub binary: TaskBinary,
    /// The agent that made the latest change ("Worker").
    pub agent: SharedString,
    pub role: Role,
    /// "step 1: find how notepad picks an encoding".
    pub step: Option<String>,
    pub rows: Vec<Row>,
    /// Every pending change of the task in the binary.
    pub changes: Vec<ChangeKey>,
}

/// A bookmark, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub address: u64,
    /// What it says ("UTF-8 mark check"); empty when only the address.
    pub label: SharedString,
    /// The function holding it, and its name.
    pub function: Option<u64>,
    pub function_name: Option<SharedString>,
    pub by: By,
    /// "you", or the agent ("Worker").
    pub who: SharedString,
    /// An agent's, waiting for you.
    pub pending: bool,
}

/// A comment at an address, as the code views show it under its
/// instruction.
#[derive(Clone, Debug, PartialEq)]
pub struct AddressComment {
    pub address: u64,
    pub text: SharedString,
    /// The agent that wrote it ("Worker"), when a task's agent did.
    pub agent: Option<SharedString>,
    /// Where the agent's change stands; `None` for yours.
    pub state: Option<State>,
}

/// What is known of one binary's annotations.
#[derive(Default)]
struct Known {
    name: SharedString,
    path: Option<PathBuf>,
    /// Zword's entries, as last read.
    entries: Vec<Entry>,
    /// Read at least once.
    read: bool,
    notes: Notes,
    notes_path: Option<PathBuf>,
    /// The notes were imported into Zword.
    imported: bool,
    /// The tasks' changes (pending and kept).
    changes: Vec<Change>,
    facts: HashMap<ChangeKey, Facts>,
    /// Address → the function holding it.
    function_of: HashMap<u64, u64>,
    /// Function → its name as shown (annotated, else the engine's).
    function_names: HashMap<u64, String>,
    error: Option<SharedString>,
    reading: Option<Task<()>>,
    read_again: bool,
    detailing: Option<Task<()>>,
    /// A read ended while details were fetched: fetch what it added after.
    detail_again: bool,
}

impl Known {
    fn pending(&self) -> impl Iterator<Item = &Change> {
        self.changes.iter().filter(|change| change.state == State::Pending)
    }

    fn entry(&self, kind: &str, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.kind == kind && entry.key == key)
    }
}

/// What Dove learned about a project's binaries.
pub struct Learn {
    session: WeakEntity<BinarySession>,
    root: PathBuf,
    /// Open binaries' IDs, by key.
    keys: HashMap<BinaryKey, String>,
    binaries: HashMap<String, Known>,
    scan: tasks::Scan,
    scanning: Option<Task<()>>,
    client: Option<Client>,
    observed: HashMap<EntityId, Subscription>,
    /// The tasks' debugger calls the view has followed.
    followed: HashSet<(EntityId, ItemId)>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct Registry(Vec<(WeakEntity<BinarySession>, Entity<Learn>)>);

impl Global for Registry {}

impl Learn {
    /// The project's `Learn`, made on first use.
    pub fn of(session: &Entity<BinarySession>, cx: &mut App) -> Entity<Learn> {
        let registry = cx.default_global::<Registry>();
        registry.0.retain(|(session, _)| session.upgrade().is_some());
        if let Some((_, learn)) = registry.0.iter().find(|(known, _)| known.entity_id() == session.entity_id()) {
            return learn.clone();
        }
        let learn = cx.new(|cx| Learn::new(session, cx));
        cx.default_global::<Registry>().0.push((session.downgrade(), learn.clone()));
        learn
    }

    fn new(session: &Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let root = session.read(cx).root(cx);
        let subscriptions = vec![
            cx.subscribe(session, |this, session, event: &SessionEvent, cx| match event {
                SessionEvent::Ready(key) => this.opened(&session, *key, cx),
                SessionEvent::Closed(key) => {
                    this.keys.remove(key);
                    cx.notify();
                }
                SessionEvent::Reconnected => {
                    this.client = None;
                }
                _ => {}
            }),
            cx.observe(&AgentStore::global(cx), |this, _, cx| this.schedule_scan(cx)),
        ];
        let mut this = Self {
            session: session.downgrade(),
            root,
            keys: HashMap::new(),
            binaries: HashMap::new(),
            scan: tasks::Scan::default(),
            scanning: None,
            client: None,
            observed: HashMap::new(),
            followed: HashSet::new(),
            _subscriptions: subscriptions,
        };
        let open: Vec<BinaryKey> = session.read(cx).binaries().iter().filter(|binary| binary.is_ready()).map(|binary| binary.key).collect();
        for key in open {
            this.opened(session, key, cx);
        }
        this.rescan(cx);
        this
    }

    // ---- Marks: what the views draw ----

    fn known(&self, key: BinaryKey) -> Option<&Known> {
        self.binaries.get(self.keys.get(&key)?)
    }

    /// Whether an agent changed names, types or comments in `function`
    /// (its start) that you haven't kept or undone: the pink pencil.
    pub fn changed_by_agent(&self, key: BinaryKey, function: u64) -> bool {
        self.known(key).is_some_and(|known| {
            known.pending().any(|change| model::function_of_entry(&change.entry, &known.function_of) == Some(function))
        })
    }

    /// Whether a bookmark is at an address of `function`.
    pub fn bookmarked(&self, key: BinaryKey, function: u64) -> bool {
        self.known(key).is_some_and(|known| {
            known.entries.iter().filter_map(Entry::bookmark).any(|at| at == function || known.function_of.get(&at) == Some(&function))
        })
    }

    /// Whether `function`'s name is yours: you gave it, or kept an
    /// agent's (the blue pencil).
    pub fn renamed_by_you(&self, key: BinaryKey, function: u64) -> bool {
        self.known(key).is_some_and(|known| {
            known
                .entry(annotations_wire::FUNCTION_NAME, &wire::hex(function))
                .is_some_and(|entry| entry.by == By::User || known.notes.holds(entry))
        })
    }

    /// The name `function` had before an agent renamed it (the header's
    /// alias), while the rename waits for you.
    pub fn original_name(&self, key: BinaryKey, function: u64) -> Option<SharedString> {
        let known = self.known(key)?;
        let change_key = (annotations_wire::FUNCTION_NAME.to_owned(), wire::hex(function));
        known.pending().find(|change| change.key() == change_key)?;
        let facts = known.facts.get(&change_key)?;
        let before = facts.before.as_ref()?.as_ref().and_then(|row| row.value.as_ref()).and_then(annotations_wire::value_text);
        Some(before.map(str::to_owned).or_else(|| facts.observed.clone()).unwrap_or_else(|| format!("sub_{function:x}")).into())
    }

    /// The functions with an agent's change waiting for you, by address.
    pub fn agent_changed_functions(&self, key: BinaryKey) -> Vec<u64> {
        let Some(known) = self.known(key) else { return Vec::new() };
        let mut functions: Vec<u64> =
            known.pending().filter_map(|change| model::function_of_entry(&change.entry, &known.function_of)).collect();
        functions.sort_unstable();
        functions.dedup();
        functions
    }

    /// The functions holding a bookmark, by address.
    pub fn bookmarked_functions(&self, key: BinaryKey) -> Vec<u64> {
        let Some(known) = self.known(key) else { return Vec::new() };
        let mut functions: Vec<u64> =
            known.entries.iter().filter_map(Entry::bookmark).filter_map(|at| known.function_of.get(&at).copied()).collect();
        functions.sort_unstable();
        functions.dedup();
        functions
    }

    /// The name given to `function` (yours, or an agent's), when one was:
    /// what the C calls it.
    pub fn given_name(&self, key: BinaryKey, function: u64) -> Option<SharedString> {
        let entry = self.known(key)?.entry(annotations_wire::FUNCTION_NAME, &wire::hex(function))?;
        entry.text().map(|name| wire::text::label(name).into())
    }

    /// The name an agent gave what `token` names, while it waits for you:
    /// the C view's pink token.
    pub fn renamed(&self, key: BinaryKey, token: &Token) -> Option<Renamed> {
        let known = self.known(key)?;
        let wanted = token.key();
        let change = known.pending().find(|change| change.key() == wanted)?;
        let facts = known.facts.get(&wanted);
        let old = facts
            .and_then(|facts| facts.before.as_ref()?.as_ref()?.value.as_ref().and_then(annotations_wire::value_text).map(str::to_owned))
            .or_else(|| facts.and_then(|facts| facts.observed.clone()))
            .or_else(|| match token {
                Token::Variable { identifier, .. } => Some(identifier.clone()),
                _ => None,
            });
        Some(Renamed { new: change.entry.text().unwrap_or_default().to_owned().into(), old: old.map(SharedString::from) })
    }

    /// The agent's pending changes in `function`, for the C view's bar:
    /// "Worker renamed 2 names here · waiting for you · Undo · Keep".
    pub fn hunk(&self, key: BinaryKey, function: u64) -> Option<Hunk> {
        let known = self.known(key)?;
        model::hunk(&known.changes, function, &known.function_of)
    }

    /// Keep the hunk of `function` ([`KeepHere`], the bar's Keep).
    pub fn keep_hunk(&mut self, key: BinaryKey, function: u64, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let (Some(id), Some(hunk)) = (self.keys.get(&key).cloned(), self.hunk(key, function)) else { return Task::ready(Ok(())) };
        self.keep(&id, hunk.changes, cx)
    }

    /// Undo the hunk of `function` ([`UndoHere`], the bar's Undo).
    pub fn undo_hunk(&mut self, key: BinaryKey, function: u64, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let (Some(id), Some(hunk)) = (self.keys.get(&key).cloned(), self.hunk(key, function)) else { return Task::ready(Ok(())) };
        self.undo(&id, hunk.changes, cx)
    }

    /// Every address comment of `key`, by address: yours, and the agents'
    /// with where each stands (pending ones show pink, "Worker · waiting
    /// for you").
    pub fn address_comments(&self, key: BinaryKey) -> Vec<AddressComment> {
        let Some(known) = self.known(key) else { return Vec::new() };
        let mut list: Vec<AddressComment> = known
            .entries
            .iter()
            .filter(|entry| entry.kind == annotations_wire::ADDRESS_COMMENT)
            .filter_map(|entry| {
                let address = annotations_wire::key_address(&entry.key)?;
                let change = known.changes.iter().find(|change| change.entry.kind == entry.kind && change.entry.key == entry.key);
                Some(AddressComment {
                    address,
                    text: wire::text::label(entry.text().unwrap_or_default()).into(),
                    agent: change.map(|change| change.writer.agent.clone()),
                    state: change.map(|change| change.state),
                })
            })
            .collect();
        list.sort_by_key(|comment| comment.address);
        list
    }

    /// The bookmarks of `key`, by address.
    pub fn bookmarks(&self, key: BinaryKey) -> Vec<Bookmark> {
        let Some(known) = self.known(key) else { return Vec::new() };
        let mut list: Vec<Bookmark> = known
            .entries
            .iter()
            .filter_map(|entry| {
                let address = entry.bookmark()?;
                let change = known.changes.iter().find(|change| change.key() == (entry.kind.clone(), entry.key.clone()));
                let label = entry.text().unwrap_or_default();
                let label = if label == wire::hex(address) { "" } else { label };
                let function = known.function_of.get(&address).copied();
                let who: SharedString = match (entry.by, change) {
                    (By::User, _) => "you".into(),
                    (By::Agent, Some(change)) => change.writer.agent.clone(),
                    (By::Agent, None) => entry.author.as_deref().map_or_else(|| "Agent".into(), |author| wire::text::label(author).into()),
                };
                Some(Bookmark {
                    address,
                    label: wire::text::label(label).into(),
                    function,
                    function_name: function
                        .and_then(|function| known.function_names.get(&function))
                        .map(|name| wire::text::label(name).into()),
                    by: entry.by,
                    who,
                    pending: change.is_some_and(|change| change.state == State::Pending),
                })
            })
            .collect();
        list.sort_by_key(|bookmark| bookmark.address);
        list
    }

    /// Bookmark `address` in `key` with `label` (the address alone when
    /// empty), or change its label.
    pub fn add_bookmark(&mut self, key: BinaryKey, address: u64, label: &str, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Some(id) = self.keys.get(&key).cloned() else { return Task::ready(Err("the binary is not open".into())) };
        let label = match label.trim() {
            "" => wire::hex(address),
            label => label.to_owned(),
        };
        let edit = annotations_wire::set_edit(annotations_wire::NOTE, &annotations_wire::bookmark_key(address), &json!(label));
        self.write(&id, vec![(edit, By::User, Some(AUTHOR.to_owned()))], cx)
    }

    /// Remove the bookmark at `address`.
    pub fn remove_bookmark(&mut self, key: BinaryKey, address: u64, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Some(id) = self.keys.get(&key).cloned() else { return Task::ready(Err("the binary is not open".into())) };
        let edit = annotations_wire::remove_edit(annotations_wire::NOTE, &annotations_wire::bookmark_key(address));
        self.write(&id, vec![(edit, By::User, Some(AUTHOR.to_owned()))], cx)
    }

    /// Bookmark `address`, or remove the bookmark there ([`ToggleBookmark`]).
    pub fn toggle_bookmark(&mut self, key: BinaryKey, address: u64, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        if self.bookmark_at(key, address).is_some() {
            self.remove_bookmark(key, address, cx)
        } else {
            self.add_bookmark(key, address, "", cx)
        }
    }

    /// The note of the bookmark at `address`, when there is one (the
    /// address itself for one without a note).
    pub fn bookmark_at(&self, key: BinaryKey, address: u64) -> Option<String> {
        self.known(key)?
            .entries
            .iter()
            .find(|entry| entry.bookmark() == Some(address))
            .map(|entry| entry.text().unwrap_or_default().to_owned())
    }

    /// Read `key`'s annotations again (after the view wrote one itself:
    /// a rename, a comment, a type).
    pub fn refresh(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Some(id) = self.keys.get(&key).cloned() {
            self.read(&id, cx);
        }
    }

    // ---- The review of a task's changes (Changes, E1) ----

    /// The binaries `task` changed with changes waiting for you.
    pub fn task_binaries(&self, task: EntityId) -> Vec<TaskBinary> {
        let mut list: Vec<TaskBinary> = self
            .binaries
            .iter()
            .filter_map(|(id, known)| {
                let pending = known.pending().filter(|change| change.writer.task == task).count();
                (pending > 0).then(|| self.task_binary(id, known, pending))
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    fn task_binary(&self, id: &str, known: &Known, pending: usize) -> TaskBinary {
        let folder = known
            .path
            .as_deref()
            .and_then(|path| path.parent()?.strip_prefix(&self.root).ok())
            .map(|folder| folder.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        TaskBinary { binary_id: id.to_owned(), name: known.name.clone(), folder: folder.into(), path: known.path.clone(), pending }
    }

    /// `task`'s pending changes to `binary_id`, as rows.
    pub fn review(&self, binary_id: &str, task: EntityId) -> Option<Review> {
        let known = self.binaries.get(binary_id)?;
        let changes: Vec<&Change> = known.pending().filter(|change| change.writer.task == task).collect();
        let last = changes.iter().max_by_key(|change| change.entry.revision)?;
        Some(Review {
            binary: self.task_binary(binary_id, known, changes.len()),
            agent: last.writer.agent.clone(),
            role: last.writer.role,
            step: last.writer.step.clone(),
            rows: model::rows(&changes, &known.facts),
            changes: changes.iter().map(|change| change.key()).collect(),
        })
    }

    /// Every pending change `task` made, by binary.
    fn task_changes(&self, task: EntityId) -> Vec<(String, Vec<ChangeKey>)> {
        self.binaries
            .iter()
            .map(|(id, known)| {
                (id.clone(), known.pending().filter(|change| change.writer.task == task).map(Change::key).collect::<Vec<_>>())
            })
            .filter(|(_, keys)| !keys.is_empty())
            .collect()
    }

    /// Keep everything `task` changed in binaries.
    pub fn keep_task(&mut self, task: EntityId, cx: &mut Context<Self>) {
        for (id, keys) in self.task_changes(task) {
            self.keep(&id, keys, cx).detach();
        }
    }

    /// Undo everything `task` changed in binaries.
    pub fn undo_task(&mut self, task: EntityId, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let undos: Vec<_> = self.task_changes(task).into_iter().map(|(id, keys)| self.undo(&id, keys, cx)).collect();
        cx.background_executor().spawn(async move {
            for undo in undos {
                undo.await?;
            }
            Ok(())
        })
    }

    /// Keep `changes` of `binary_id`: they go in the notes, as they are.
    pub fn keep(&mut self, binary_id: &str, changes: Vec<ChangeKey>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Some(known) = self.binaries.get_mut(binary_id) else { return Task::ready(Ok(())) };
        for (kind, key) in &changes {
            if let Some(entry) = known.entries.iter().find(|entry| &entry.kind == kind && &entry.key == key) {
                known.notes.put(entry.clone());
            }
        }
        for change in known.changes.iter_mut() {
            if changes.contains(&change.key()) {
                change.state = State::Kept;
            }
        }
        cx.notify();
        self.save_notes(binary_id, cx)
    }

    /// Undo `changes` of `binary_id`: what each entry held before comes
    /// back through Zword (or the entry goes).
    pub fn undo(&mut self, binary_id: &str, changes: Vec<ChangeKey>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let id = binary_id.to_owned();
        let missing: Vec<ChangeKey> = self
            .binaries
            .get(binary_id)
            .map(|known| {
                changes
                    .iter()
                    .filter(|key| {
                        let rev = known.entry(&key.0, &key.1).map(|entry| entry.revision);
                        known.facts.get(*key).is_none_or(|facts| facts.before.is_none() || facts.revision != rev)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            if !missing.is_empty() {
                let client =
                    this.update(cx, |this, cx| this.client(cx)).map_err(|_| SharedString::from("dove closed the project"))?.await?;
                let revisions: Vec<(ChangeKey, u64)> = this
                    .read_with(cx, |this, _| {
                        let known = this.binaries.get(&id);
                        missing.iter().filter_map(|key| Some((key.clone(), known?.entry(&key.0, &key.1)?.revision))).collect()
                    })
                    .unwrap_or_default();
                let id2 = id.clone();
                let befores = cx
                    .background_executor()
                    .spawn(async move {
                        let mut found = Vec::new();
                        for (key, revision) in revisions {
                            found.push((key.clone(), revision, history_before(&client, &id2, &key, revision).await));
                        }
                        found
                    })
                    .await;
                let _ = this.update(cx, |this, _| {
                    if let Some(known) = this.binaries.get_mut(&id) {
                        for (key, revision, before) in befores {
                            let slot = known.facts.entry(key).or_default();
                            slot.before = before;
                            slot.revision = Some(revision);
                        }
                    }
                });
            }
            let edits = this
                .read_with(cx, |this, _| {
                    let known = this.binaries.get(&id)?;
                    let mut edits = Vec::new();
                    for change in known.changes.iter().filter(|change| changes.contains(&change.key())) {
                        let (edit, by, author) = model::undo_edit(change, known.facts.get(&change.key()))?;
                        // A value signed by a task would read as the task's
                        // change again: put it back as yours.
                        let (by, author) = match author {
                            Some(author) if this.scan.authors.contains_key(&author) => (By::User, Some(AUTHOR.to_owned())),
                            author => (by, author.or_else(|| Some(AUTHOR.to_owned()))),
                        };
                        edits.push((edit, by, author));
                    }
                    Some(edits)
                })
                .ok()
                .flatten()
                .ok_or_else(|| SharedString::from("Dove could not read what these held before. Try again."))?;
            let write =
                this.update(cx, |this, cx| this.write(&id, edits, cx)).map_err(|_| SharedString::from("dove closed the project"))?;
            write.await?;
            // Undone now; the read the write started confirms it.
            let _ = this.update(cx, |this, cx| {
                if let Some(known) = this.binaries.get_mut(&id) {
                    for change in known.changes.iter_mut().filter(|change| changes.contains(&change.key())) {
                        change.state = State::Undone;
                    }
                }
                cx.notify();
            });
            Ok(())
        })
    }

    /// Save `edits` (each with who states it) through Zword, in one batch
    /// per writer, then read the binary again.
    fn write(
        &mut self,
        binary_id: &str,
        edits: Vec<(Value, By, Option<String>)>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), SharedString>> {
        let id = binary_id.to_owned();
        let client = self.client(cx);
        cx.spawn(async move |this, cx| {
            let client = client.await?;
            let mut batches: Vec<((By, Option<String>), Vec<Value>)> = Vec::new();
            for (edit, by, author) in edits {
                match batches.iter_mut().find(|(writer, _)| *writer == (by, author.clone())) {
                    Some((_, batch)) => batch.push(edit),
                    None => batches.push(((by, author), vec![edit])),
                }
            }
            let id2 = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    for ((by, author), edits) in batches {
                        for chunk in edits.chunks(annotations_wire::MAX_BATCH) {
                            let arguments = annotations_wire::annotate_arguments(&id2, chunk.to_vec(), by, author.as_deref());
                            let reply = client.call("annotate", arguments).await.map_err(|error| wire::text::label(&error.message()))?;
                            if let Written::Refused(message) = annotations_wire::parse_written(&reply) {
                                return Err(message);
                            }
                        }
                    }
                    Ok(())
                })
                .await;
            let _ = this.update(cx, |this, cx| this.read(&id, cx));
            result.map_err(SharedString::from)
        })
    }

    /// Record `entries`, written to `binary_id` (named `name`) as they
    /// were carried over from another build of it, as kept in its notes;
    /// then read it again.
    pub fn carry(&mut self, binary_id: &str, name: &str, entries: Vec<Entry>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let known = self.binaries.entry(binary_id.to_owned()).or_default();
        if known.name.is_empty() {
            known.name = name.to_owned().into();
        }
        if known.imported {
            for entry in &entries {
                known.notes.put(entry.clone());
            }
            let save = self.save_notes(binary_id, cx);
            self.read(binary_id, cx);
            return save;
        }
        // Not read yet: the file gets them, and the first read imports it.
        let folder = self.notes_folder();
        let (id, name) = (binary_id.to_owned(), name.to_owned());
        cx.spawn(async move |this, cx| {
            let id2 = id.clone();
            cx.background_executor()
                .spawn(async move {
                    let (mut notes, path) = notes::read(&folder, &name, &id2)?;
                    if notes.sha256.is_empty() {
                        notes = Notes::new(&name, &id2);
                    }
                    for entry in entries {
                        notes.put(entry);
                    }
                    notes::write(&folder, path.as_deref(), &notes).map_err(|error| format!("Dove could not save what it learned: {error}"))
                })
                .await
                .map_err(SharedString::from)?;
            let _ = this.update(cx, |this, cx| this.read(&id, cx));
            Ok(())
        })
    }

    // ---- Reading ----

    /// The project's connection: an open binary's, else Dove's own.
    fn client(&mut self, cx: &mut Context<Self>) -> Task<Result<Client, SharedString>> {
        if let Some(client) = self.client.clone() {
            return Task::ready(Ok(client));
        }
        if let Some(client) =
            self.session.upgrade().and_then(|session| session.read(cx).binaries().iter().find_map(|binary| binary.client.clone()))
        {
            self.client = Some(client.clone());
            return Task::ready(Ok(client));
        }
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let client = cx
                .background_executor()
                .spawn(async move { Client::connect(Engine::global(), Some(&root)).await })
                .await
                .map_err(|error| SharedString::from(format!("{error:#}")))?;
            let _ = this.update(cx, |this, _| this.client = Some(client.clone()));
            Ok(client)
        })
    }

    /// `key` finished opening: read its annotations (importing its notes
    /// first).
    fn opened(&mut self, session: &Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) {
        let session = session.read(cx);
        let Some(binary) = session.get(key) else { return };
        let Some(id) = binary.binary_id.clone() else { return };
        if let Some(client) = binary.client.clone() {
            self.client = Some(client);
        }
        self.keys.insert(key, id.clone());
        let known = self.binaries.entry(id.clone()).or_default();
        known.name = binary.name.clone();
        known.path = Some(binary.path.clone());
        self.read(&id, cx);
    }

    /// A task's transcript moved: read the tasks' writes again soon.
    fn schedule_scan(&mut self, cx: &mut Context<Self>) {
        if self.scanning.is_some() {
            return;
        }
        self.scanning = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SCAN_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.scanning = None;
                this.rescan(cx);
            });
        }));
    }

    /// Read which task wrote what; read again every binary whose writes
    /// changed.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        let mut sessions = Vec::new();
        for task in crate::tasks::tasks_of(Some(&self.root), cx) {
            sessions.push(task.session);
        }
        for session in sessions {
            self.observed.entry(session.entity_id()).or_insert_with(|| cx.observe(&session, |this, _, cx| this.schedule_scan(cx)));
        }
        self.follow_debuggers(cx);
        let scan = tasks::scan(&self.root, cx);
        if scan == self.scan {
            return;
        }
        let mut stale: HashSet<String> =
            scan.binaries.iter().filter(|(id, written)| self.scan.binaries.get(*id) != Some(written)).map(|(id, _)| id.clone()).collect();
        if scan.authors != self.scan.authors {
            stale.extend(self.binaries.keys().cloned());
        }
        for (id, written) in &scan.binaries {
            let known = self.binaries.entry(id.clone()).or_default();
            if known.path.is_none()
                && let Some(path) = written.paths.first()
            {
                known.name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
                known.path = Some(path.clone());
            }
            if known.name.is_empty() {
                known.name = id.chars().take(12).collect::<String>().into();
            }
        }
        self.scan = scan;
        for id in stale {
            self.read(&id, cx);
        }
    }

    /// The tasks' debugger calls that finished since the last scan: the
    /// Binary view follows the session of each binary they used (the
    /// engine's connection is the view's too).
    fn follow_debuggers(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else { return };
        let mut moved: Vec<(BinaryKey, Option<u64>)> = Vec::new();
        for call in tasks::debug_calls(&self.root, cx) {
            if !self.followed.insert(call.id.clone()) {
                continue;
            }
            let found = session.read(cx).binaries().iter().find(|binary| {
                call.binary_id.as_deref().is_some_and(|id| binary.binary_id.as_deref() == Some(id))
                    || call.path.as_deref().is_some_and(|path| same_file(path, &binary.path))
            });
            let Some(key) = found.map(|binary| binary.key) else { continue };
            match moved.iter_mut().find(|(at, _)| *at == key) {
                Some((_, memory)) => *memory = call.memory.or(*memory),
                None => moved.push((key, call.memory)),
            }
        }
        for (key, memory) in moved {
            crate::pages::binary::debug::follow(&session, key, memory, cx);
        }
    }

    /// Read `id`'s annotations: import its notes the first time, list every
    /// entry, work out the changes and save the notes; then the details
    /// the rows and marks need.
    fn read(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(known) = self.binaries.get_mut(id) else { return };
        if known.reading.is_some() {
            known.read_again = true;
            return;
        }
        let import = !known.imported;
        let name = known.name.to_string();
        let folder = self.notes_folder();
        let client = self.client(cx);
        let key = id.to_owned();
        let id = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result: Result<(Option<(Notes, Option<PathBuf>)>, Vec<Entry>), SharedString> = async {
                let client = client.await?;
                let id = id.clone();
                cx.background_executor()
                    .spawn(async move {
                        let notes = if import {
                            let read = notes::read(&folder, &name, &id).map_err(SharedString::from)?;
                            if !read.0.is_empty() {
                                let entries: Vec<Entry> = read.0.entries().cloned().collect();
                                let reply = client
                                    .call("import_annotations", annotations_wire::import_arguments(&id, &entries))
                                    .await
                                    .map_err(|error| SharedString::from(wire::text::label(&error.message())))?;
                                if let Written::Refused(message) = annotations_wire::parse_written(&reply) {
                                    log::warn!("importing the notes of {name}: {message}");
                                }
                            }
                            Some(read)
                        } else {
                            None
                        };
                        Ok((notes, list_all(&client, &id).await?))
                    })
                    .await
            }
            .await;
            let _ = this.update(cx, |this, cx| this.was_read(&id, result, cx));
        });
        if let Some(known) = self.binaries.get_mut(&key) {
            known.reading = Some(task);
        }
    }

    fn was_read(&mut self, id: &str, result: Result<(Option<(Notes, Option<PathBuf>)>, Vec<Entry>), SharedString>, cx: &mut Context<Self>) {
        let attribution = self.scan.attribution(id);
        let Some(known) = self.binaries.get_mut(id) else { return };
        known.reading = None;
        match result {
            Ok((notes, entries)) => {
                if let Some((notes, path)) = notes {
                    known.notes = notes;
                    known.notes_path = path;
                    known.imported = true;
                }
                if known.notes.sha256.is_empty() {
                    known.notes = Notes::new(&known.name, id);
                }
                let mut followed = known.notes.follow(&entries);
                followed.name = known.name.to_string();
                known.notes = followed;
                known.changes = model::changes(&entries, &attribution, &known.notes);
                known.entries = entries;
                known.read = true;
                known.error = None;
            }
            Err(error) => {
                log::warn!("reading the annotations of {}: {error}", known.name);
                known.error = Some(error);
            }
        }
        let again = std::mem::take(&mut known.read_again);
        let read = known.read;
        if read {
            self.save_notes(id, cx).detach();
            self.detail(id, cx);
        }
        if again {
            self.read(id, cx);
        }
        cx.notify();
    }

    /// Where the project keeps its notes now.
    fn notes_folder(&self) -> PathBuf {
        notes::folder(&self.root, crate::ai::binary::where_to_keep(&self.root) == crate::ai::binary::KeepIn::Project)
    }

    /// Write `id`'s notes file, if they changed.
    fn save_notes(&mut self, id: &str, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let Some(known) = self.binaries.get(id) else { return Task::ready(Ok(())) };
        if !known.read {
            return Task::ready(Ok(()));
        }
        let folder = self.notes_folder();
        let notes = known.notes.clone();
        // A file in another place (the setting changed) is left; the new
        // place gets the notes.
        let path = known.notes_path.clone().filter(|path| path.parent() == Some(folder.as_path()));
        let id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let written = cx.background_executor().spawn(async move { notes::write(&folder, path.as_deref(), &notes) }).await;
            match written {
                Ok(path) => {
                    let _ = this.update(cx, |this, _| {
                        if let Some(known) = this.binaries.get_mut(&id) {
                            known.notes_path = path;
                        }
                    });
                    Ok(())
                }
                Err(error) => Err(format!("Dove could not save what it learned: {error}").into()),
            }
        })
    }

    /// Fetch what the rows and marks need and isn't known: each pending
    /// change's value before, callers, reads and names; the function of
    /// every address entry.
    fn detail(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(known) = self.binaries.get_mut(id)
            && known.detailing.is_some()
        {
            known.detail_again = true;
            return;
        }
        let Some(known) = self.binaries.get(id) else { return };
        let mut wanted: Vec<(ChangeKey, u64)> = known
            .pending()
            .filter(|change| {
                known.facts.get(&change.key()).is_none_or(|facts| facts.before.is_none() || facts.revision != Some(change.entry.revision))
            })
            .map(|change| (change.key(), change.entry.revision))
            .collect();
        wanted.sort();
        let mut addresses: Vec<u64> = known
            .entries
            .iter()
            .filter(|entry| entry.bookmark().is_some() || known.pending().any(|change| change.entry == **entry))
            .filter_map(|entry| match annotations_wire::place(&entry.kind, &entry.key) {
                annotations_wire::Place::Address(address) => Some(address),
                _ => None,
            })
            .filter(|address| !known.function_of.contains_key(address))
            .collect();
        addresses.sort_unstable();
        addresses.dedup();
        let mut functions: Vec<u64> = known
            .pending()
            .filter_map(|change| match annotations_wire::place(&change.entry.kind, &change.entry.key) {
                annotations_wire::Place::Function(function) => Some(function),
                _ => None,
            })
            .filter(|function| !known.function_names.contains_key(function))
            .collect();
        functions.sort_unstable();
        functions.dedup();
        if wanted.is_empty() && addresses.is_empty() && functions.is_empty() {
            return;
        }
        let client = self.client(cx);
        let key = id.to_owned();
        let id = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let Ok(client) = client.await else {
                let _ = this.update(cx, |this, cx| {
                    this.client = None;
                    if let Some(known) = this.binaries.get_mut(&id) {
                        known.detailing = None;
                        known.detail_again = false;
                    }
                    cx.notify();
                });
                return;
            };
            let binary = id.clone();
            let found = cx.background_executor().spawn(async move { details(&client, &binary, wanted, addresses, functions).await }).await;
            let _ = this.update(cx, |this, cx| {
                let mut again = false;
                if let Some(known) = this.binaries.get_mut(&id) {
                    known.detailing = None;
                    again = std::mem::take(&mut known.detail_again);
                    for (key, facts) in found.facts {
                        let slot = known.facts.entry(key).or_default();
                        let same_rev = slot.revision == facts.revision;
                        let before = if same_rev { facts.before.or(slot.before.take()) } else { facts.before };
                        *slot = Facts { before, ..facts };
                    }
                    known.function_of.extend(found.function_of);
                    known.function_names.extend(found.function_names);
                    // A variable's row names its function.
                    let names = known.function_names.clone();
                    for change in &known.changes {
                        if let annotations_wire::Place::Function(function) = annotations_wire::place(&change.entry.kind, &change.entry.key)
                            && let Some(name) = names.get(&function)
                        {
                            known.facts.entry(change.key()).or_default().function = Some(name.clone());
                        }
                    }
                }
                if again {
                    this.detail(&id, cx);
                }
                cx.notify();
            });
        });
        if let Some(known) = self.binaries.get_mut(&key) {
            known.detailing = Some(task);
        }
    }

    /// What the automation harness's `state` reports under
    /// `binary.learn`: each binary's pending changes and bookmarks.
    pub fn automation_state(&self) -> Value {
        let binaries: Vec<Value> = self
            .binaries
            .iter()
            .map(|(id, known)| {
                json!({
                    "binary_id": id,
                    "name": known.name.as_ref(),
                    "read": known.read,
                    "error": known.error.as_ref().map(|error| error.as_ref()),
                    "notes": known.notes_path,
                    "pending": known.pending().map(|change| json!({
                        "kind": change.entry.kind, "key": change.entry.key, "value": change.entry.value,
                        "task": change.writer.task.as_u64(), "agent": change.writer.agent.as_ref(),
                    })).collect::<Vec<_>>(),
                    "kept": known.changes.iter().filter(|change| change.state == State::Kept).count(),
                    "bookmarks": known.entries.iter().filter_map(Entry::bookmark).map(wire::hex).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "binaries": binaries })
    }
}

/// Every entry of `id`, page by page.
async fn list_all(client: &Client, id: &str) -> Result<Vec<Entry>, SharedString> {
    let mut entries = Vec::new();
    let mut offset = 0;
    for _ in 0..MAX_PAGES {
        let reply = call(client, "annotations", annotations_wire::list_arguments(id, offset)).await?;
        let page =
            annotations_wire::Page::parse(&reply).ok_or_else(|| SharedString::from("Dove could not read the notes for this binary."))?;
        entries.extend(page.entries);
        match page.next_offset {
            Some(next) if next > offset => offset = next,
            _ => break,
        }
    }
    Ok(entries)
}

/// Call `tool`, repeating while the engine prepares.
async fn call(client: &Client, tool: &str, arguments: Value) -> Result<Value, SharedString> {
    for _ in 0..MAX_AGAIN {
        match settle(client.call(tool, arguments.clone()).await) {
            Settled::Answer(reply) => return Ok(reply),
            Settled::Again { after_ms, .. } => {
                smol::Timer::after(Duration::from_millis(after_ms.max(50))).await;
            }
            Settled::TooLarge(_) => return Err("the answer was too large".into()),
            Settled::Failed(message) => return Err(message.into()),
        }
    }
    Err("the engine is still preparing".into())
}

/// What `(kind, key)` held before `revision`, from its history.
async fn history_before(client: &Client, id: &str, key: &ChangeKey, revision: u64) -> Option<Option<annotations_wire::Revision>> {
    let reply = call(client, "annotations", annotations_wire::history_arguments(id, &key.0, &key.1)).await.ok()?;
    let history = annotations_wire::parse_history(&reply);
    annotations_wire::before(&history, revision, reply["status"] == "complete")
}

#[derive(Default)]
struct Details {
    facts: Vec<(ChangeKey, Facts)>,
    function_of: HashMap<u64, u64>,
    function_names: HashMap<u64, String>,
}

/// The function `function_at` places `address` in, and its shown and
/// observed names.
async fn function_at(client: &Client, id: &str, address: u64) -> Option<(u64, Option<String>, Option<String>)> {
    let reply = call(client, "function_at", json!({ "binary_id": id, "address": wire::hex(address) })).await.ok()?;
    let function = &reply["function"];
    let start = wire::parse_address(&function["address"])?;
    let observed = function["name"].as_str().map(str::to_owned);
    // An unnamed function shows as the engine prints it (`sub_<address>`).
    let shown = function["annotation"]["name"]
        .as_str()
        .or_else(|| function["shown_name"].as_str())
        .map(str::to_owned)
        .or_else(|| observed.clone())
        .or_else(|| Some(format!("sub_{start:x}")));
    Some((start, shown, observed))
}

async fn details(client: &Client, id: &str, wanted: Vec<(ChangeKey, u64)>, addresses: Vec<u64>, functions: Vec<u64>) -> Details {
    let mut found = Details::default();
    let binary = BinaryRef::Id(id.to_owned());
    let mut observed: HashMap<u64, Option<String>> = HashMap::new();
    for function in functions {
        if let Some((start, shown, seen)) = function_at(client, id, function).await {
            if let Some(shown) = shown {
                found.function_names.insert(start, shown);
            }
            observed.insert(function, seen);
        }
    }
    for address in addresses {
        if let Some((start, shown, _)) = function_at(client, id, address).await {
            found.function_of.insert(address, start);
            if let Some(shown) = shown {
                found.function_names.entry(start).or_insert(shown);
            }
        }
    }
    for ((kind, key), revision) in wanted {
        let mut facts = Facts {
            revision: Some(revision),
            before: history_before(client, id, &(kind.clone(), key.clone()), revision).await,
            ..Facts::default()
        };
        let address = annotations_wire::key_address(&key);
        match (kind.as_str(), address) {
            (annotations_wire::FUNCTION_NAME, Some(address)) => {
                facts.observed = observed.get(&address).cloned().flatten();
                if let Ok(reply) = call(client, "callers", CallDirection::Callers.arguments(&binary, address, 0)).await
                    && let Ok(page) = CallPage::parse(&reply, CallDirection::Callers)
                {
                    facts.callers = Some(page.total.unwrap_or(page.rows.len()));
                }
            }
            (annotations_wire::GLOBAL_NAME, Some(address)) => {
                if let Ok(reply) = call(client, "xrefs", XrefTarget::Address(address).arguments(&binary, 0, 256)).await
                    && let Ok(page) = XrefPage::parse(&reply)
                {
                    let reads =
                        page.rows.iter().filter(|row| matches!(row.kind, XrefKind::Read | XrefKind::ReadWrite | XrefKind::Offset)).count();
                    facts.reads = Some(if reads > 0 { reads } else { page.total.unwrap_or(page.rows.len()) });
                }
            }
            _ => {}
        }
        found.facts.push(((kind, key), facts));
    }
    found
}

/// What [`KeepHere`], [`UndoHere`] and [`ToggleBookmark`] do at the active
/// binary's place (the function shown, the address selected), when no view
/// with a caret of its own took them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Here {
    Keep,
    Undo,
    Bookmark,
}

/// Do `what` at the active place of `session`'s binary; a failure is said
/// in the window.
pub fn act_here(session: &Entity<BinarySession>, what: Here, window: &mut Window, cx: &mut App) {
    let Some((key, place)) = session.read(cx).active().and_then(|binary| Some((binary.key, binary.place.clone()?))) else { return };
    let learn = Learn::of(session, cx);
    // A new bookmark takes a note in the C in front (state 23's "writes ff
    // fe before saving"); removing one takes nothing.
    let noted = match what {
        Here::Bookmark => place.address.or(place.function).filter(|address| learn.read(cx).bookmark_at(key, *address).is_none()),
        _ => None,
    };
    let done = learn.update(cx, |learn, cx| match what {
        Here::Keep => place.function.map(|function| learn.keep_hunk(key, function, cx)),
        Here::Undo => place.function.map(|function| learn.undo_hunk(key, function, cx)),
        Here::Bookmark => place.address.or(place.function).map(|address| learn.toggle_bookmark(key, address, cx)),
    });
    let Some(done) = done else { return };
    let session = session.clone();
    window
        .spawn(cx, async move |cx| match done.await {
            Ok(()) => {
                if let Some(address) = noted {
                    let _ = cx.update(|window, cx| crate::pages::binary::note_bookmark(&session, key, address, window, cx));
                }
            }
            Err(message) => {
                let _ = cx.update(|window, cx| crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, message));
            }
        })
        .detach();
}

/// Whether `a` and `b` name the same file (a task's path joined to its
/// folder, the view's as opened: separators and letter case may differ).
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || a.to_string_lossy().replace('\\', "/").eq_ignore_ascii_case(&b.to_string_lossy().replace('\\', "/"))
}

/// `session`'s `Learn`, when one was made.
pub fn existing(session: &Entity<BinarySession>, cx: &App) -> Option<Entity<Learn>> {
    let registry = cx.try_global::<Registry>()?;
    registry.0.iter().find(|(known, _)| known.entity_id() == session.entity_id()).map(|(_, learn)| learn.clone())
}

/// The project's `Learn` for the window's workspace.
pub fn of_workspace(workspace: &Entity<crate::workspace::Workspace>, cx: &mut App) -> Entity<Learn> {
    let session = workspace.read(cx).binary_session().clone();
    Learn::of(&session, cx)
}
