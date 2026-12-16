//! An open binary's file changed on disk (state 08): a rebuild, an update.
//!
//! [`Changed`], one per project, looks at each open binary's file on the
//! project's poll (Dove's file panes check theirs the same way: the file's
//! modified time and length). Once a change has held still for two polls,
//! the new file is compared with the one Dove read (`diff_binaries`; the
//! engine keeps a snapshot of every file it read, so the old version stays
//! readable): a file with the same bytes is no change, else the binary's
//! documents show the card that says how many of its functions still match.
//!
//! - **Read the new version:** each name and note saved on the old build
//!   moves to its function's match in the new one ([`carried`]) and is
//!   written there as the user's or the agent's it was, kept (not waiting
//!   for review); then the binary opens again from the new file, and the
//!   comparison of the two lists the functions that have no match.
//! - **Keep the old one:** the card goes; the snapshot stays open until the
//!   binary is closed.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

use dove_binary::{
    Client, Engine,
    stage::{self, Staged},
    wire::{
        self, BinaryRef,
        annotations::{self as notes, Entry},
        diff::{Counts, DiffRequest, Listing, Pair, View},
    },
};
use gpui_kit::*;

use crate::{
    binary::{
        learn::Learn,
        session::{BinaryKey, BinarySession, Place, SessionEvent, call_message},
    },
    pages::binary::code::fetch,
    project::{Project, ProjectEvent},
};

/// The author carried-over entries are written with: not a task's, so
/// they are kept, never waiting for review.
pub const CARRIED_BY: &str = "dove.carried";
/// Pages of annotations read from the old build (16k entries).
const MAX_NOTE_PAGES: usize = 64;

/// A file's modified time and length.
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// Where a binary's file stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// As Dove read it (or kept as it was).
    Same,
    /// It changed; comparing the new file with the old one.
    Checking,
    /// It changed: the card shows.
    Found(Found),
    /// Read the new version was pressed.
    Reading(Found),
    /// The new version couldn't be read or compared.
    Failed { found: Option<Found>, message: SharedString },
}

/// What the comparison of the new file with the old found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub new_id: String,
    pub counts: Counts,
}

impl Found {
    /// The card's sentence: "Your names and notes carry over wherever a
    /// function still matches: 518 of 522 do. The other 4 are listed so you
    /// can check them."
    pub fn sentence(&self) -> String {
        let total = self.counts.old_functions();
        let other = self.counts.unpaired_old();
        match other {
            0 => format!("Your names and notes carry over wherever a function still matches: all {total} do."),
            1 => format!(
                "Your names and notes carry over wherever a function still matches: {} of {total} do. The other one is listed so you can check it.",
                self.counts.matched
            ),
            _ => format!(
                "Your names and notes carry over wherever a function still matches: {} of {total} do. The other {other} are listed so you can check them.",
                self.counts.matched
            ),
        }
    }
}

struct Watch {
    path: PathBuf,
    /// What the file was when it was read (or last kept).
    known: Option<Stamp>,
    /// A change seen at the last poll, not yet settled.
    moving: Option<Stamp>,
    state: State,
    /// The inbox copy of the new file, for a file outside the project.
    staged: Option<Staged>,
    _task: Option<Task<()>>,
}

/// Every open binary's file of one project, watched.
pub struct Changed {
    session: WeakEntity<BinarySession>,
    watches: HashMap<BinaryKey, Watch>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct Registry(HashMap<EntityId, Entity<Changed>>);

impl Global for Registry {}

impl Changed {
    /// The watcher of `session`'s binaries, made with it the first time
    /// (the workspace makes it with the session).
    pub fn of(session: &Entity<BinarySession>, project: &Entity<Project>, cx: &mut App) -> Entity<Changed> {
        let id = session.entity_id();
        if let Some(changed) = Self::get(session, cx) {
            return changed;
        }
        let changed = cx.new(|cx| Changed::new(session, project, cx));
        cx.default_global::<Registry>().0.insert(id, changed.clone());
        cx.observe_release(session, move |_, cx| {
            cx.default_global::<Registry>().0.remove(&id);
        })
        .detach();
        changed
    }

    /// The watcher of `session`'s binaries, once made.
    pub fn get(session: &Entity<BinarySession>, cx: &App) -> Option<Entity<Changed>> {
        cx.try_global::<Registry>()?.0.get(&session.entity_id()).cloned()
    }

    fn new(session: &Entity<BinarySession>, project: &Entity<Project>, cx: &mut Context<Self>) -> Changed {
        let subscriptions = vec![
            cx.subscribe(session, |this, session, event: &SessionEvent, cx| match *event {
                SessionEvent::Ready(key) => this.opened(&session, key, cx),
                SessionEvent::Closed(key) => {
                    this.watches.remove(&key);
                    show_cards(session, cx);
                }
                // A document that opened since shows the card too.
                SessionEvent::Navigated(_) | SessionEvent::Activated(_) => show_cards(session, cx),
                _ => {}
            }),
            cx.subscribe(project, |this, _, event: &ProjectEvent, cx| {
                if matches!(event, ProjectEvent::Tick) {
                    this.poll(cx);
                }
            }),
        ];
        let mut this = Changed { session: session.downgrade(), watches: HashMap::new(), _subscriptions: subscriptions };
        let ready: Vec<BinaryKey> =
            session.read(cx).binaries().iter().filter(|binary| binary.is_ready()).map(|binary| binary.key).collect();
        for key in ready {
            this.opened(session, key, cx);
        }
        this
    }

    /// Where `key`'s file stands.
    pub fn state(&self, key: BinaryKey) -> Option<&State> {
        self.watches.get(&key).map(|watch| &watch.state)
    }

    fn opened(&mut self, session: &Entity<BinarySession>, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(binary) = session.read(cx).get(key).filter(|binary| binary.is_ready()) else {
            return;
        };
        if binary.parent.is_some() {
            return;
        }
        let path = binary.path.clone();
        let known = stamp(&path);
        self.watches.insert(key, Watch { path, known, moving: None, state: State::Same, staged: None, _task: None });
    }

    /// The project's poll: look at each file that isn't being compared.
    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut settled = Vec::new();
        for (key, watch) in &mut self.watches {
            if !matches!(watch.state, State::Same) || watch.known.is_none() {
                continue;
            }
            let now = stamp(&watch.path);
            if now.is_none() || now == watch.known {
                watch.moving = None;
                continue;
            }
            // A file being written changes from one poll to the next.
            if watch.moving == now {
                settled.push(*key);
            } else {
                watch.moving = now;
            }
        }
        for key in settled {
            self.check(key, cx);
        }
    }

    /// Compare `key`'s new file with the version Dove read.
    fn check(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let session = session.read(cx);
        let root = session.root(cx);
        let Some((client, old_id)) = session.get(key).and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?))) else {
            return;
        };
        let Some(watch) = self.watches.get_mut(&key) else {
            return;
        };
        watch.state = State::Checking;
        let stamped = watch.moving.take();
        let path = watch.path.clone();
        let executor = cx.background_executor().clone();
        watch._task = Some(cx.spawn(async move |this, cx| {
            let compared = compare(&client, &old_id, &path, &root, &executor).await;
            let _ = this.update(cx, |this, cx| {
                let Some(watch) = this.watches.get_mut(&key) else {
                    return;
                };
                watch.known = stamped.or(watch.known);
                watch.state = match compared {
                    Ok((found, _)) if found.new_id == old_id => State::Same,
                    Ok((found, staged)) => {
                        watch.staged = staged;
                        State::Found(found)
                    }
                    Err(message) => State::Failed { found: None, message },
                };
                watch._task = None;
                cx.notify();
                if let Some(session) = this.session.upgrade() {
                    show_cards(session.clone(), cx);
                }
            });
        }));
        cx.notify();
    }

    /// Keep the old one: the card goes, the snapshot stays open.
    pub fn keep_old(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Some(watch) = self.watches.get_mut(&key) {
            watch.state = State::Same;
            watch.known = stamp(&watch.path);
            watch.staged = None;
            cx.notify();
        }
        if let Some(session) = self.session.upgrade() {
            show_cards(session.clone(), cx);
        }
    }

    /// Read the new version: carry the names and notes over, then open the
    /// binary again from the new file, with the comparison in front.
    pub fn read_new(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let Some(watch) = self.watches.get_mut(&key) else {
            return;
        };
        let found = match &watch.state {
            State::Found(found) | State::Failed { found: Some(found), .. } => found.clone(),
            _ => return,
        };
        let binary = session.read(cx).get(key);
        let Some((client, old_id, name, place)) =
            binary.and_then(|binary| Some((binary.client.clone()?, binary.binary_id.clone()?, binary.name.clone(), binary.place.clone())))
        else {
            return;
        };
        watch.state = State::Reading(found.clone());
        let path = watch.path.clone();
        let new_id = found.new_id.clone();
        let executor = cx.background_executor().clone();
        let shown = session.clone();
        watch._task = Some(cx.spawn(async move |this, cx| {
            let carried = carry(&client, &old_id, &new_id, &executor).await;
            let outcome = match carried {
                Ok((entries, pairs)) => {
                    let learn = cx.update(|cx| Learn::of(&session, cx));
                    let saved = learn.update(cx, |learn, cx| learn.carry(&new_id, &name, entries, cx));
                    match saved.await {
                        Ok(()) => Ok(pairs),
                        Err(message) => Err(message),
                    }
                }
                Err(message) => Err(message),
            };
            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(pairs) => {
                        this.watches.remove(&key);
                        let place = place.and_then(|place| moved_place(&place, &pairs));
                        session.update(cx, |session, cx| {
                            session.close(key, cx);
                            let new_key = session.open(path, cx);
                            let page = crate::pages::binary::compare::snapshot_page(&old_id);
                            if let Some(place) = place {
                                session.navigate(new_key, place, cx);
                            }
                            session.navigate_page(new_key, page, cx);
                        });
                    }
                    Err(message) => {
                        if let Some(watch) = this.watches.get_mut(&key) {
                            watch.state = State::Failed { found: Some(found), message };
                        }
                    }
                }
                cx.notify();
                show_cards(session.clone(), cx);
            });
        }));
        cx.notify();
        show_cards(shown, cx);
    }
}

/// Put the card on the documents of the binaries whose file changed, once
/// the update in progress is over (the card reads this watcher).
fn show_cards(session: Entity<BinarySession>, cx: &mut App) {
    cx.defer(move |cx| crate::pages::binary::compare::changed::sync(&session, cx));
}

/// The new file compared with the old build: its ID and the counts, and
/// the inbox copy that must live while it is used.
async fn compare(
    client: &Client,
    old_id: &str,
    path: &Path,
    root: &Path,
    executor: &BackgroundExecutor,
) -> Result<(Found, Option<Staged>), SharedString> {
    let (new, staged) = new_reference(path, root)?;
    let request = DiffRequest::new(BinaryRef::Id(old_id.to_owned()), new, View::Summary);
    let reply = fetch::call(client, "diff_binaries", request.arguments(), executor, |_| {}).await?;
    let listing = Listing::<Pair>::parse(&reply);
    if let Some(message) = listing.message {
        return Err(message.into());
    }
    let new_id = listing.new_id.ok_or_else(|| SharedString::from("The new file could not be read."))?;
    let counts = listing.counts.ok_or_else(|| SharedString::from("The comparison has no counts."))?;
    Ok((Found { new_id, counts }, staged))
}

/// How the engine reads `path`: by its path in the project, or through a
/// copy in the inbox for a file outside it.
pub fn new_reference(path: &Path, root: &Path) -> Result<(BinaryRef, Option<Staged>), SharedString> {
    if path.starts_with(root) {
        return Ok((BinaryRef::Path(path.to_string_lossy().into_owned()), None));
    }
    let staged = stage::stage(&Engine::global().inbox(), path)
        .map_err(|error| SharedString::from(format!("Dove could not copy the file for analysis: {error}")))?;
    Ok((BinaryRef::Path(staged.path().to_string_lossy().into_owned()), Some(staged)))
}

/// Every page of a listing view.
pub async fn all_rows<T: wire::diff::Row>(
    client: &Client,
    mut request: DiffRequest,
    executor: &BackgroundExecutor,
) -> Result<Vec<T>, SharedString> {
    let mut rows = Vec::new();
    loop {
        let reply = fetch::call(client, "diff_binaries", request.arguments(), executor, |_| {}).await?;
        let page = Listing::<T>::parse(&reply);
        if let Some(message) = page.message {
            return Err(message.into());
        }
        rows.extend(page.rows);
        match page.next_offset.filter(|next| *next > request.offset) {
            Some(next) => request.offset = next,
            None => return Ok(rows),
        }
    }
}

/// Move the old build's annotations to the new one: the entries written
/// and the pairs they moved by.
async fn carry(
    client: &Client,
    old_id: &str,
    new_id: &str,
    executor: &BackgroundExecutor,
) -> Result<(Vec<Entry>, Vec<Pair>), SharedString> {
    let (old, new) = (BinaryRef::Id(old_id.to_owned()), BinaryRef::Id(new_id.to_owned()));
    let mut pairs = Vec::new();
    for view in [View::Identical, View::Changed] {
        let request = DiffRequest { full: true, ..DiffRequest::new(old.clone(), new.clone(), view) };
        pairs.extend(all_rows::<Pair>(client, request, executor).await?);
    }
    let mut entries = Vec::new();
    let mut offset = 0;
    for _ in 0..MAX_NOTE_PAGES {
        let reply = client
            .call("annotations", notes::list_arguments(old_id, offset))
            .await
            .map_err(|error| SharedString::from(call_message(&error)))?;
        let page = notes::Page::parse(&reply)
            .ok_or_else(|| SharedString::from(wire::common::reply_message(&reply, "The saved names could not be read.")))?;
        entries.extend(page.entries);
        match page.next_offset.filter(|next| *next > offset) {
            Some(next) => offset = next,
            None => break,
        }
    }
    let moved = carried(&entries, &pairs);
    if !moved.is_empty() {
        let reply = client
            .call("import_annotations", notes::import_arguments(new_id, &moved))
            .await
            .map_err(|error| SharedString::from(call_message(&error)))?;
        if let notes::Written::Refused(message) = notes::parse_written(&reply) {
            return Err(message.into());
        }
    }
    Ok((moved, pairs))
}

/// Where the old build's `key` (an address, `0x…/v3`, or none) lands in
/// the new build. A function's start moves with its match; an address
/// inside a function, and a variable, move only with a function whose code
/// is the same (elsewhere the instructions, and the C a variable is pinned
/// to, differ); `function_level` entries (names, comments) move with any
/// match.
fn moved_key(key: &str, pairs: &[Pair], function_level: bool) -> Option<String> {
    if let Some((function, variable)) = notes::variable_key(key) {
        let pair = pairs.iter().find(|pair| pair.old.address == function && pair.identical)?;
        return Some(format!("{}/{variable}", wire::hex(pair.new.address)));
    }
    let address = notes::key_address(key)?;
    if let Some(pair) = pairs.iter().find(|pair| pair.old.address == address) {
        return (function_level || pair.identical).then(|| wire::hex(pair.new.address));
    }
    let pair = pairs.iter().find(|pair| pair.identical && pair.old.contains(address))?;
    Some(wire::hex(address - pair.old.address + pair.new.address))
}

/// The old build's `entries` as the new build's, each where its function
/// moved (see [`moved_key`]); an entry with no place there is left out.
/// Entries about the binary as a whole (notes, tags, type definitions)
/// come as they are. Each is written as kept: the same writer (`by`), the
/// author [`CARRIED_BY`].
pub fn carried(entries: &[Entry], pairs: &[Pair]) -> Vec<Entry> {
    entries
        .iter()
        .filter_map(|entry| {
            let key = match entry.kind.as_str() {
                notes::FUNCTION_NAME | notes::FUNCTION_COMMENT => moved_key(&entry.key, pairs, true)?,
                // Data moves with no function to follow.
                notes::GLOBAL_NAME | notes::TYPE_GLOBAL => return None,
                notes::NOTE => match entry.bookmark() {
                    Some(address) => {
                        notes::bookmark_key(u64::from_str_radix(&moved_key(&wire::hex(address), pairs, false)?[2..], 16).ok()?)
                    }
                    None => entry.key.clone(),
                },
                _ if notes::key_address(&entry.key).is_some() || notes::variable_key(&entry.key).is_some() => {
                    moved_key(&entry.key, pairs, false)?
                }
                _ => entry.key.clone(),
            };
            Some(Entry { key, author: Some(CARRIED_BY.to_owned()), revision: 0, ..entry.clone() })
        })
        .collect()
}

/// `place` in the new build, when its function has a match.
fn moved_place(place: &Place, pairs: &[Pair]) -> Option<Place> {
    let function = place.function?;
    let pair = pairs.iter().find(|pair| pair.old.address == function)?;
    let address = place.address.map(|address| match pair.identical && pair.old.contains(address) {
        true => address - pair.old.address + pair.new.address,
        false => pair.new.address,
    });
    Some(Place { function: Some(pair.new.address), address, name: place.name.clone() })
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_binary::wire::{annotations::By, diff::Function};
    use serde_json::{Value, json};

    use super::*;

    fn pair(old: u64, new: u64, size: u64, identical: bool) -> Pair {
        Pair {
            old: Function { address: old, size: Some(size), ..Function::default() },
            new: Function { address: new, size: Some(size), ..Function::default() },
            identical,
            ..Pair::default()
        }
    }

    fn entry(kind: &str, key: &str, value: Value, by: By) -> Entry {
        Entry { kind: kind.into(), key: key.into(), value, by, author: Some("task-7".into()), time_ms: 5, revision: 12 }
    }

    #[test]
    fn names_and_notes_move_with_their_functions() {
        let pairs = [pair(0x14000ca20, 0x14000caa0, 0x200, false), pair(0x140010000, 0x140010040, 0x100, true)];
        let entries = [
            entry(notes::FUNCTION_NAME, "0x14000ca20", json!("detect_encoding"), By::User),
            entry(notes::FUNCTION_COMMENT, "0x14000ca20", json!("Reads the byte order mark."), By::Agent),
            // In a changed function: its instructions moved unevenly.
            entry(notes::ADDRESS_COMMENT, "0x14000ca42", json!("BOM check"), By::User),
            entry(notes::VARIABLE_NAME, "0x14000ca20/v6", json!({"name": "mark"}), By::User),
            // In an identical function: same offset.
            entry(notes::ADDRESS_COMMENT, "0x140010010", json!("loop"), By::User),
            entry(notes::VARIABLE_NAME, "0x140010000/v1", json!({"name": "count"}), By::Agent),
            entry(notes::NOTE, &notes::bookmark_key(0x140010020), json!("here"), By::User),
            entry(notes::NOTE, "release", json!("2412"), By::User),
            // A function with no match, and data.
            entry(notes::FUNCTION_NAME, "0x14000f5c8", json!("gone"), By::User),
            entry(notes::GLOBAL_NAME, "0x14002a010", json!("g_table"), By::User),
        ];
        let carried = carried(&entries, &pairs);
        let keys: Vec<(&str, &str)> = carried.iter().map(|entry| (entry.kind.as_str(), entry.key.as_str())).collect();
        assert_eq!(
            keys,
            [
                (notes::FUNCTION_NAME, "0x14000caa0"),
                (notes::FUNCTION_COMMENT, "0x14000caa0"),
                (notes::ADDRESS_COMMENT, "0x140010050"),
                (notes::VARIABLE_NAME, "0x140010040/v1"),
                (notes::NOTE, "bookmark.0x140010060"),
                (notes::NOTE, "release"),
            ]
        );
        assert!(carried.iter().all(|entry| entry.author.as_deref() == Some(CARRIED_BY)), "never a task's: kept, not waiting for review");
        assert_eq!(carried[1].by, By::Agent, "who stated it stays");
        assert_eq!(carried[0].value, json!("detect_encoding"));
    }

    #[test]
    fn the_card_counts_the_old_builds_functions() {
        let found = |matched, removed, unmatched_old| Found {
            new_id: String::new(),
            counts: Counts { matched, removed, unmatched_old, ..Counts::default() },
        };
        assert_eq!(
            found(518, 3, 1).sentence(),
            "Your names and notes carry over wherever a function still matches: 518 of 522 do. The other 4 are listed so you can check them."
        );
        assert_eq!(found(10, 0, 0).sentence(), "Your names and notes carry over wherever a function still matches: all 10 do.");
        assert!(found(9, 1, 0).sentence().ends_with("9 of 10 do. The other one is listed so you can check it."));
    }

    #[test]
    fn the_place_follows_its_function() {
        let pairs = [pair(0x1000, 0x1080, 0x40, true), pair(0x2000, 0x2100, 0x40, false)];
        let at = |function, address| Place { function: Some(function), address: Some(address), name: None };
        assert_eq!(moved_place(&at(0x1000, 0x1010), &pairs), Some(at(0x1080, 0x1090)));
        assert_eq!(moved_place(&at(0x2000, 0x2010), &pairs), Some(at(0x2100, 0x2100)), "a changed function's start");
        assert_eq!(moved_place(&at(0x3000, 0x3000), &pairs), None);
    }
}
