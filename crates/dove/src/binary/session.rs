//! A project's open binaries: one [`BinarySession`] per project workspace,
//! which the Binary view's page and every view in it read. Opening a file
//! copies it into the engine's inbox when it is outside the project,
//! connects to the project's Zword server and imports the file; the views
//! then fetch with the binary's [`dove_binary::Client`].
//!
//! The session also keeps where the user is in each binary (a [`Place`] in
//! its code, or one of its [`Page`]s), the trail of stops Back and Forward
//! walk across binaries, the engine's notes the Output pane lists, and
//! which document the Binary view shows in front.

use std::path::{Path, PathBuf};

use dove_binary::{
    CallError, Client, Engine,
    stage::{self, Staged},
    wire::{self, BinaryRef},
};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::{project::Project, workspace::Workspace};

/// An open binary, for the life of the session (not reused after close).
pub type BinaryKey = u64;

/// Where an open binary's import stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    /// Copying, connecting to the engine or importing.
    Opening,
    Ready,
    /// The file could not be opened, with the reason in the user's words
    /// (Zword's message when it refused the file).
    Failed(SharedString),
}

/// What the import said about the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportFacts {
    /// "PE", "ELF", "Mach-O"…
    pub format: SharedString,
    /// "x64", "ARM64"…
    pub architecture: SharedString,
    pub entry: Option<u64>,
    pub image_base: Option<u64>,
    /// The file's size in bytes.
    pub size: Option<u64>,
}

/// A place in a binary: a function (by its start address) and the
/// address selected in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// The function's start address.
    pub function: Option<u64>,
    /// The selected address (in the function, or anywhere without one).
    pub address: Option<u64>,
    /// The function's name, when known.
    pub name: Option<SharedString>,
}

/// A page of a binary a document shows instead of a place in its code: its
/// Overview, its Types, one class. `kind` is the document kind's name
/// (`crate::pages::binary::document`), `key` what tells two pages of that
/// kind apart (empty when a binary has one).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Page {
    pub kind: &'static str,
    pub key: SharedString,
}

impl Page {
    pub fn new(kind: &'static str) -> Self {
        Self { kind, key: SharedString::default() }
    }
}

/// Where the user is in a binary: a place in its code, or one of its pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Place(Place),
    Page(Page),
}

/// How much a note of the engine's log matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteLevel {
    Info,
    Warning,
    Error,
}

/// One line of the engine's log for this project (the Output pane).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub at: std::time::SystemTime,
    /// The binary it is about, when it is about one.
    pub binary: Option<SharedString>,
    pub level: NoteLevel,
    pub text: SharedString,
}

/// The document the Binary view shows in front, as the view reports it:
/// for the status bar, automation and whoever asks what the user looks at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub binary: Option<BinaryKey>,
    /// The document kind's name ("function", "overview").
    pub kind: &'static str,
    pub title: SharedString,
    /// A function document's mode ("C", "Assembly", "Graph").
    pub mode: Option<&'static str>,
    /// The caret's line in the C, when it shows.
    pub line: Option<usize>,
    /// The file offset of the selected address, when known.
    pub file_offset: Option<u64>,
    /// The words the status bar starts with ("Line 10 · 0x10000ca62").
    pub status: Vec<SharedString>,
    /// The calling convention the function was read with ("Microsoft x64").
    pub convention: Option<SharedString>,
    /// `status` is the whole bar, item by item: the document names its
    /// format and what runs it itself (an Android method's "APK · DEX",
    /// "Dalvik"; a kernel's "Mach-O fileset", "AArch64").
    pub whole: bool,
}

/// The most notes kept.
const MAX_NOTES: usize = 2000;

/// What a session tells its views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// A binary was added; it is opening.
    Opened(BinaryKey),
    /// A binary's opening ended: [`OpenBinary::load`] says how (ready or
    /// failed).
    Ready(BinaryKey),
    /// Another binary became the active one.
    Activated(BinaryKey),
    /// The binary's place changed through a navigation (one Back undoes).
    Navigated(BinaryKey),
    /// The selected address moved inside the binary's place.
    Selected(BinaryKey),
    Closed(BinaryKey),
    /// The session dropped its Zword client (reconnecting or closing all).
    Reconnected,
}

/// One open binary.
pub struct OpenBinary {
    pub key: BinaryKey,
    /// The file the user opened (canonical).
    pub path: PathBuf,
    /// Its file name.
    pub name: SharedString,
    pub load: Load,
    /// The connection to the project's Zword server, once ready.
    pub client: Option<Client>,
    /// Zword's ID of the imported binary, once ready.
    pub binary_id: Option<String>,
    pub facts: Option<ImportFacts>,
    /// Where the user is in its code.
    pub place: Option<Place>,
    /// The page the user is on instead of a place in the code, if any.
    pub page: Option<Page>,
    /// The copy in the engine's inbox of a file outside the project, kept
    /// while the binary is open.
    staged: Option<Staged>,
    /// Who waits for the opening to end ([`BinarySession::when_ready`]).
    waiters: Vec<smol::channel::Sender<Result<(), SharedString>>>,
    _opening: Option<Task<()>>,
    /// The container this binary is a member of (a kext of a kernelcache,
    /// a DEX or library of an APK), opened with
    /// [`BinarySession::open_member`]; it closes with it.
    pub parent: Option<BinaryKey>,
    /// The string whose use the user went to from the Strings tab.
    pub string_use: Option<StringUse>,
    /// What brought the user to the place they're at (a string, a
    /// search): the agents composer's chip names it while they stay.
    pub pinned: Option<Pinned>,
}

/// What brought the user to a place: its chip in the agents composer
/// (`L"UTF-8 with BOM"`; `0xfeff`, "6 hits").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    /// The place's address: the chip names it while the user is there.
    pub site: u64,
    pub name: SharedString,
    pub detail: SharedString,
}

/// A string the user went to a use of (B1): the C view shows it in the
/// card of the line that uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StringUse {
    /// The instruction that uses it: the place's address.
    pub site: u64,
    /// Where the string is.
    pub address: u64,
    /// As the Strings tab lists it: `L"UTF-8 with BOM"`.
    pub literal: SharedString,
    /// "UTF-16 LE", "ASCII".
    pub encoding: SharedString,
    /// The section it is in: ".rdata".
    pub section: Option<SharedString>,
    /// Its bytes, the terminator with them.
    pub size: u64,
}

impl OpenBinary {
    /// How requests name this binary: its ID, once imported.
    pub fn reference(&self) -> Option<BinaryRef> {
        self.binary_id.clone().map(BinaryRef::Id)
    }

    /// x86-64 code (so far as its facts say; assumed until they come): a
    /// bare bracketed address in its instructions is RIP-relative.
    pub fn is_x64(&self) -> bool {
        self.facts.as_ref().is_none_or(|facts| {
            let architecture = facts.architecture.to_ascii_lowercase();
            ["x64", "x86_64", "x86-64", "amd64"].iter().any(|name| architecture.contains(name))
        })
    }

    pub fn is_ready(&self) -> bool {
        self.load == Load::Ready
    }
}

/// What to show in a binary: a function by name, an address, or both (the
/// address inside the named function).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub function: Option<String>,
    pub address: Option<u64>,
}

/// A project's open binaries, the active one and the trail of places.
pub struct BinarySession {
    project: Entity<Project>,
    /// The project's workspace, whose Binary view shows the session.
    workspace: WeakEntity<Workspace>,
    binaries: Vec<OpenBinary>,
    active: Option<BinaryKey>,
    next_key: BinaryKey,
    trail: Trail,
    /// The connection to the project's server, shared by its binaries.
    client: Option<Client>,
    notes: Vec<Note>,
    shown: Shown,
    /// Words the status bar shows for a binary instead of the document's
    /// place ("Paused · 0x412d1c" while the debugger holds it).
    status: Vec<(BinaryKey, SharedString)>,
}

impl EventEmitter<SessionEvent> for BinarySession {}

impl BinarySession {
    pub fn new(project: Entity<Project>, workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        registry::add(cx.weak_entity(), cx);
        Self {
            project,
            workspace,
            binaries: Vec::new(),
            active: None,
            next_key: 1,
            trail: Trail::default(),
            client: None,
            notes: Vec::new(),
            shown: Shown::default(),
            status: Vec::new(),
        }
    }

    /// Show `words` in the status bar for `key` instead of where the
    /// document in front is, or the document's own words again with `None`.
    pub fn set_status_words(&mut self, key: BinaryKey, words: Option<SharedString>, cx: &mut Context<Self>) {
        self.status.retain(|(at, _)| *at != key);
        self.status.extend(words.map(|words| (key, words)));
        cx.notify();
    }

    /// The words set for `key` with [`Self::set_status_words`].
    pub fn status_words(&self, key: BinaryKey) -> Option<&SharedString> {
        self.status.iter().find(|(at, _)| *at == key).map(|(_, words)| words)
    }

    /// The engine's log for this project, oldest first.
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    /// Add a line to the engine's log (the Output pane): about binary `key`
    /// when given.
    pub fn note(&mut self, key: Option<BinaryKey>, level: NoteLevel, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let binary = key.and_then(|key| self.get(key)).map(|binary| binary.name.clone());
        self.notes.push(Note { at: std::time::SystemTime::now(), binary, level, text: text.into() });
        if self.notes.len() > MAX_NOTES {
            self.notes.drain(..self.notes.len() - MAX_NOTES);
        }
        cx.notify();
    }

    /// The document the Binary view shows in front.
    pub fn shown(&self) -> &Shown {
        &self.shown
    }

    /// The Binary view reports the document in front.
    pub fn set_shown(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            cx.notify();
        }
    }

    /// The project's workspace.
    pub fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    /// The project folder the session's binaries are analysed in.
    pub fn root(&self, cx: &App) -> PathBuf {
        self.project.read(cx).root().to_path_buf()
    }

    /// The open binaries, in the order they opened.
    pub fn binaries(&self) -> &[OpenBinary] {
        &self.binaries
    }

    pub fn is_empty(&self) -> bool {
        self.binaries.is_empty()
    }

    pub fn active(&self) -> Option<&OpenBinary> {
        self.active.and_then(|key| self.get(key))
    }

    pub fn active_key(&self) -> Option<BinaryKey> {
        self.active
    }

    pub fn get(&self, key: BinaryKey) -> Option<&OpenBinary> {
        self.binaries.iter().find(|binary| binary.key == key)
    }

    fn get_mut(&mut self, key: BinaryKey) -> Option<&mut OpenBinary> {
        self.binaries.iter_mut().find(|binary| binary.key == key)
    }

    /// The open binary of `path` (canonical); members share their
    /// container's path and are not it.
    pub fn find_path(&self, path: &Path) -> Option<BinaryKey> {
        self.binaries.iter().find(|binary| binary.path == path && binary.parent.is_none()).map(|binary| binary.key)
    }

    /// Open a member of container `parent` that the engine already
    /// materialized as `binary_id` (a kext, a native library, a DEX), named
    /// `name`, and make it active; the same member again is the binary
    /// already open. It is read (`inspect_artifact`) for its facts and emits
    /// `Ready` like a file; it opens no document by itself (its opener
    /// navigates). `None` when `parent` is not open.
    pub fn open_member(
        &mut self,
        parent: BinaryKey,
        binary_id: String,
        name: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Option<BinaryKey> {
        if let Some(key) = self
            .binaries
            .iter()
            .find(|binary| binary.parent == Some(parent) && binary.binary_id.as_deref() == Some(&binary_id))
            .map(|binary| binary.key)
        {
            self.activate(key, cx);
            return Some(key);
        }
        let path = self.get(parent)?.path.clone();
        let key = self.next_key;
        self.next_key += 1;
        self.binaries.push(OpenBinary {
            key,
            path,
            name: name.into(),
            load: Load::Opening,
            client: None,
            binary_id: Some(binary_id),
            facts: None,
            place: None,
            page: None,
            staged: None,
            waiters: Vec::new(),
            _opening: None,
            parent: Some(parent),
            string_use: None,
            pinned: None,
        });
        self.start_opening(key, cx);
        self.active = Some(key);
        cx.emit(SessionEvent::Opened(key));
        cx.emit(SessionEvent::Activated(key));
        cx.notify();
        Some(key)
    }

    /// Open `path` and make it the active binary; one already open becomes
    /// active again (one that failed is opened again).
    pub fn open(&mut self, path: PathBuf, cx: &mut Context<Self>) -> BinaryKey {
        let path = crate::workspace::dunce_canonical(&path);
        if let Some(key) = self.find_path(&path) {
            if matches!(self.get(key).map(|binary| &binary.load), Some(Load::Failed(_))) {
                self.start_opening(key, cx);
            }
            self.activate(key, cx);
            return key;
        }
        let key = self.next_key;
        self.next_key += 1;
        let name: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        self.binaries.push(OpenBinary {
            key,
            path,
            name,
            load: Load::Opening,
            client: None,
            binary_id: None,
            facts: None,
            place: None,
            page: None,
            staged: None,
            waiters: Vec::new(),
            _opening: None,
            parent: None,
            string_use: None,
            pinned: None,
        });
        self.start_opening(key, cx);
        self.active = Some(key);
        cx.emit(SessionEvent::Opened(key));
        cx.emit(SessionEvent::Activated(key));
        cx.notify();
        key
    }

    fn start_opening(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let client = self.client.clone();
        let Some(binary) = self.get_mut(key) else {
            return;
        };
        binary.load = Load::Opening;
        let path = binary.path.clone();
        let member = binary.parent.and(binary.binary_id.clone());
        let opening = match &member {
            Some(_) => format!("Opening {}", binary.name),
            None => format!("Opening {}", path.display()),
        };
        self.note(Some(key), NoteLevel::Info, opening, cx);
        let task = cx.spawn(async move |this, cx| {
            let imported = cx
                .background_executor()
                .spawn(async move {
                    match member {
                        Some(binary_id) => read_member(binary_id, &root, client).await,
                        None => import(&path, &root, client).await,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| this.opened(key, imported, cx));
        });
        if let Some(binary) = self.get_mut(key) {
            binary._opening = Some(task);
        }
    }

    fn opened(&mut self, key: BinaryKey, imported: Result<Imported, String>, cx: &mut Context<Self>) {
        let client = match &imported {
            Ok(imported) => Some(imported.client.clone()),
            Err(_) => None,
        };
        let Some(binary) = self.get_mut(key) else {
            return;
        };
        let note;
        let result = match imported {
            Ok(imported) => {
                let facts = &imported.facts;
                let mut words: Vec<String> =
                    [&facts.format, &facts.architecture].into_iter().filter(|word| !word.is_empty()).map(|word| word.to_string()).collect();
                words.extend(facts.entry.map(|entry| format!("entry {}", wire::hex(entry))));
                words.extend(facts.size.map(|size| format!("{size} bytes")));
                if imported.staged.is_some() {
                    words.push("read from a copy in the engine's inbox".to_owned());
                }
                note = Some((NoteLevel::Info, format!("Read {}: {}", binary.name, words.join(" · "))));
                // Shown at the entry until something else is asked for.
                if binary.place.is_none() && binary.waiters.is_empty() {
                    binary.place = imported.facts.entry.map(|entry| Place { function: Some(entry), address: Some(entry), name: None });
                }
                binary.load = Load::Ready;
                binary.client = Some(imported.client);
                binary.binary_id = Some(imported.binary_id);
                binary.facts = Some(imported.facts);
                binary.staged = imported.staged;
                Ok(())
            }
            Err(message) => {
                note = Some((NoteLevel::Error, format!("{} couldn't be opened: {message}", binary.name)));
                let message = SharedString::from(message);
                binary.load = Load::Failed(message.clone());
                Err(message)
            }
        };
        binary._opening = None;
        for waiter in binary.waiters.drain(..) {
            let _ = waiter.try_send(result.clone());
        }
        if client.is_some() {
            self.client = client;
        }
        if let Some((level, text)) = note {
            self.note(Some(key), level, text, cx);
        }
        cx.emit(SessionEvent::Ready(key));
        cx.notify();
    }

    /// Wait for `key`'s opening to end: `Ok` once it is ready.
    pub fn when_ready(&mut self, key: BinaryKey) -> impl Future<Output = Result<(), SharedString>> + use<> {
        let (sender, receiver) = smol::channel::bounded(1);
        match self.get_mut(key) {
            None => {
                let _ = sender.try_send(Err("the binary was closed".into()));
            }
            Some(binary) => match &binary.load {
                Load::Ready => {
                    let _ = sender.try_send(Ok(()));
                }
                Load::Failed(message) => {
                    let _ = sender.try_send(Err(message.clone()));
                }
                Load::Opening => binary.waiters.push(sender),
            },
        }
        async move { receiver.recv().await.unwrap_or_else(|_| Err("the binary was closed".into())) }
    }

    /// Make `key` the active binary.
    pub fn activate(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if self.active == Some(key) || self.get(key).is_none() {
            return;
        }
        self.active = Some(key);
        cx.emit(SessionEvent::Activated(key));
        cx.notify();
    }

    /// Close `key` and its members; another open binary becomes active
    /// when it was.
    pub fn close(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let members: Vec<BinaryKey> = self.binaries.iter().filter(|binary| binary.parent == Some(key)).map(|binary| binary.key).collect();
        for member in members {
            self.close(member, cx);
        }
        let Some(ix) = self.binaries.iter().position(|binary| binary.key == key) else {
            return;
        };
        let closed = self.binaries.remove(ix);
        for waiter in &closed.waiters {
            let _ = waiter.try_send(Err("the binary was closed".into()));
        }
        let name = closed.name.clone();
        drop(closed);
        self.note(None, NoteLevel::Info, format!("Closed {name}"), cx);
        if self.shown.binary == Some(key) {
            self.shown = Shown::default();
        }
        self.trail.forget(key);
        cx.emit(SessionEvent::Closed(key));
        if self.active == Some(key) {
            self.active = self.binaries.get(ix.min(self.binaries.len().saturating_sub(1))).map(|binary| binary.key);
            if let Some(active) = self.active {
                cx.emit(SessionEvent::Activated(active));
            }
        }
        cx.notify();
    }

    /// Connect to the engine again and read every open binary anew (the
    /// engine's settings changed, so its server was started again): each
    /// goes back to opening and emits `Ready` when read, so the views fetch
    /// again; places, pages, the trail and the documents stay.
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.client = None;
        cx.emit(SessionEvent::Reconnected);
        let keys: Vec<BinaryKey> = self.binaries.iter().map(|binary| binary.key).collect();
        for key in keys {
            if let Some(binary) = self.get_mut(key) {
                binary.client = None;
            }
            self.start_opening(key, cx);
        }
        cx.notify();
    }

    /// Close every binary and the connection (the project's folder changed).
    pub fn close_all(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<BinaryKey> = self.binaries.iter().map(|binary| binary.key).collect();
        for key in keys {
            self.close(key, cx);
        }
        self.client = None;
        cx.emit(SessionEvent::Reconnected);
    }

    /// Go to `place` in `key`, making it active: the place left goes on
    /// the trail Back walks.
    pub fn navigate(&mut self, key: BinaryKey, place: Place, cx: &mut Context<Self>) {
        self.go(key, Stop::Place(place), cx);
    }

    /// Go to `place`, a use of `string` (the Strings tab's double click):
    /// the line there shows the string in its card.
    pub fn navigate_to_string_use(&mut self, key: BinaryKey, place: Place, string: StringUse, cx: &mut Context<Self>) {
        self.go(key, Stop::Place(place), cx);
        if let Some(binary) = self.get_mut(key) {
            binary.pinned = Some(Pinned { site: string.site, name: string.literal.clone(), detail: SharedString::default() });
            binary.string_use = Some(string);
        }
        cx.notify();
    }

    /// Go to `place`, a hit of a search: the composer's chip names the
    /// search (`0xfeff`, "6 hits") while the user is there.
    pub fn navigate_to_hit(&mut self, key: BinaryKey, place: Place, search: Option<Pinned>, cx: &mut Context<Self>) {
        self.go(key, Stop::Place(place), cx);
        if let Some(binary) = self.get_mut(key) {
            binary.pinned = search;
        }
        cx.notify();
    }

    /// The search pinned under `name` found more: its chip says so.
    pub fn refresh_pin(&mut self, key: BinaryKey, name: &str, detail: SharedString, cx: &mut Context<Self>) {
        let Some(pinned) = self.get_mut(key).and_then(|binary| binary.pinned.as_mut()) else {
            return;
        };
        if pinned.name.as_ref() == name && pinned.detail != detail {
            pinned.detail = detail;
            cx.notify();
        }
    }

    /// Go to `page` of `key` (its Overview, its Types…), making it active:
    /// a step Back undoes, as [`Self::navigate`]'s.
    pub fn navigate_page(&mut self, key: BinaryKey, page: Page, cx: &mut Context<Self>) {
        self.go(key, Stop::Page(page), cx);
    }

    fn go(&mut self, key: BinaryKey, to: Stop, cx: &mut Context<Self>) {
        if self.get(key).is_none() {
            return;
        }
        let from = self.current();
        if from.as_ref().is_some_and(|(at, shown)| *at == key && *shown == to) {
            return;
        }
        if let Some(from) = from {
            self.trail.went(from);
        }
        self.arrive((key, to), cx);
    }

    /// Move the selection to `address` inside `key`'s place, without a
    /// step on the trail.
    pub fn select(&mut self, key: BinaryKey, address: u64, cx: &mut Context<Self>) {
        let Some(binary) = self.get_mut(key) else {
            return;
        };
        let place = binary.place.get_or_insert_with(Place::default);
        if place.address == Some(address) {
            return;
        }
        place.address = Some(address);
        cx.emit(SessionEvent::Selected(key));
        cx.notify();
    }

    pub fn can_go_back(&self) -> bool {
        !self.trail.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.trail.forward.is_empty()
    }

    /// Back to the place before the last navigation.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        let current = self.current();
        if let Some(to) = self.trail.back(current) {
            self.arrive(to, cx);
        }
    }

    /// Forward to the place Back left.
    pub fn forward(&mut self, cx: &mut Context<Self>) {
        let current = self.current();
        if let Some(to) = self.trail.forward(current) {
            self.arrive(to, cx);
        }
    }

    /// The active binary and where the user is in it.
    pub fn current(&self) -> Option<(BinaryKey, Stop)> {
        let binary = self.active()?;
        let stop = match &binary.page {
            Some(page) => Stop::Page(page.clone()),
            None => Stop::Place(binary.place.clone()?),
        };
        Some((binary.key, stop))
    }

    fn arrive(&mut self, (key, stop): (BinaryKey, Stop), cx: &mut Context<Self>) {
        if let Some(binary) = self.get_mut(key) {
            match stop {
                Stop::Place(place) => {
                    binary.place = Some(place);
                    binary.page = None;
                }
                Stop::Page(page) => binary.page = Some(page),
            }
        }
        if self.active != Some(key) {
            self.active = Some(key);
            cx.emit(SessionEvent::Activated(key));
        }
        cx.emit(SessionEvent::Navigated(key));
        cx.notify();
    }

    /// What the automation harness's `state` reports: every open binary
    /// (its key, name, path, load, ID, facts and place) and the active one.
    #[cfg(automation)]
    pub fn automation_state(&self) -> Value {
        let binaries: Vec<Value> = self
            .binaries
            .iter()
            .map(|binary| {
                let (load, error) = match &binary.load {
                    Load::Opening => ("opening", None),
                    Load::Ready => ("ready", None),
                    Load::Failed(message) => ("failed", Some(message.to_string())),
                };
                json!({
                    "key": binary.key,
                    "name": binary.name.as_ref(),
                    "path": binary.path,
                    "load": load,
                    "error": error,
                    "binary_id": binary.binary_id,
                    "format": binary.facts.as_ref().map(|facts| facts.format.as_ref()),
                    "architecture": binary.facts.as_ref().map(|facts| facts.architecture.as_ref()),
                    "entry": binary.facts.as_ref().and_then(|facts| facts.entry).map(wire::hex),
                    "place": binary.place.as_ref().map(|place| json!({
                        "function": place.function.map(wire::hex),
                        "address": place.address.map(wire::hex),
                        "name": place.name.as_ref().map(|name| name.as_ref()),
                    })),
                    "page": binary.page.as_ref().map(|page| json!({"kind": page.kind, "key": page.key.as_ref()})),
                })
            })
            .collect();
        let shown = &self.shown;
        json!({
            "binaries": binaries,
            "active": self.active,
            "can_go_back": self.can_go_back(),
            "can_go_forward": self.can_go_forward(),
            "document": (!shown.kind.is_empty()).then(|| json!({
                "binary": shown.binary,
                "kind": shown.kind,
                "title": shown.title.as_ref(),
                "mode": shown.mode,
                "line": shown.line,
                "status": shown.status.iter().map(|word| word.as_ref()).collect::<Vec<_>>(),
            })),
            "notes": self.notes.len(),
        })
    }

    /// Show `target` in `key` once it is ready: a function name is looked
    /// up (`find_function`), an address is placed in its function
    /// (`function_at`). The place shown, or why there is none.
    pub fn show(&mut self, key: BinaryKey, target: Target, cx: &mut Context<Self>) -> Task<Result<Place, SharedString>> {
        self.activate(key, cx);
        let ready = self.when_ready(key);
        cx.spawn(async move |this, cx| {
            ready.await?;
            let (client, id, current) = this
                .read_with(cx, |this, _| {
                    let binary = this.get(key)?;
                    Some((binary.client.clone()?, binary.binary_id.clone()?, binary.place.clone()))
                })
                .ok()
                .flatten()
                .ok_or_else(|| SharedString::from("the binary was closed"))?;
            if target.function.is_none() && target.address.is_none() {
                return Ok(current.unwrap_or_default());
            }
            let place = cx.background_executor().spawn(async move { resolve(&client, &id, &target).await }).await?;
            this.update(cx, |this, cx| this.navigate(key, place.clone(), cx)).map_err(|_| SharedString::from("dove closed the project"))?;
            Ok(place)
        })
    }
}

/// What an import gives an open binary.
struct Imported {
    client: Client,
    binary_id: String,
    facts: ImportFacts,
    staged: Option<Staged>,
}

/// Copy `path` into the inbox when it is outside `root`, connect (unless
/// `client` is the project's connection already) and import it.
async fn import(path: &Path, root: &Path, client: Option<Client>) -> Result<Imported, String> {
    let engine = Engine::global();
    let staged = match path.starts_with(root) {
        true => None,
        false => Some(stage::stage(&engine.inbox(), path).map_err(|error| format!("Dove could not copy the file for analysis: {error}"))?),
    };
    let read = staged.as_ref().map_or(path, Staged::path);
    let client = match client {
        Some(client) => client,
        None => Client::connect(engine, Some(root)).await.map_err(|error| format!("{error:#}"))?,
    };
    let reply = client.call("import_artifact", json!({ "path": read.to_string_lossy() })).await.map_err(|error| call_message(&error))?;
    let (binary_id, mut facts) = import_reply(&reply)?;
    // A managed assembly is a PE whose code is CIL: only its headers say
    // so (state 16).
    if reply["observed"]["kind"] == "pe"
        && let Ok(inspected) = client.call("inspect_artifact", json!({ "binary_id": binary_id, "limit": 1 })).await
        && inspected["observed"]["clr"].is_object()
    {
        facts.format = ".NET".into();
    }
    Ok(Imported { client, binary_id, facts, staged })
}

/// A failed call's message in the user's words.
pub fn call_message(error: &CallError) -> String {
    wire::text::label(&error.message())
}

/// Read the facts of member `binary_id` of a container (`inspect_artifact`).
async fn read_member(binary_id: String, root: &Path, client: Option<Client>) -> Result<Imported, String> {
    let client = match client {
        Some(client) => client,
        None => Client::connect(Engine::global(), Some(root)).await.map_err(|error| format!("{error:#}"))?,
    };
    let reply =
        client.call("inspect_artifact", json!({ "binary_id": binary_id, "limit": 1 })).await.map_err(|error| call_message(&error))?;
    let facts = member_facts(&reply);
    Ok(Imported { client, binary_id, facts, staged: None })
}

/// The facts of an `inspect_artifact` reply: an executable's are under
/// `observed.image`, a container's or bytecode's kind is `observed.kind`.
fn member_facts(reply: &Value) -> ImportFacts {
    let observed = &reply["observed"];
    let image = &observed["image"];
    let kind = image["format"].as_str().or(observed["kind"].as_str()).unwrap_or_default();
    ImportFacts {
        format: format_label(kind).into(),
        architecture: machine(kind, image["architecture"].as_str().unwrap_or_default()).into(),
        entry: wire::parse_address(&image["entry"]),
        image_base: wire::parse_address(&image["image_base"]),
        size: observed["size"].as_u64().or(reply["size"].as_u64()),
    }
}

/// The binary ID and facts of an `import_artifact` reply.
fn import_reply(reply: &Value) -> Result<(String, ImportFacts), String> {
    let id = reply["binary_id"].as_str().filter(|id| wire::common::valid_binary_id(id));
    let Some(id) = id else {
        return Err(wire::common::reply_message(reply, "Dove could not open this file"));
    };
    let observed = &reply["observed"];
    let kind = observed["kind"].as_str().unwrap_or_default();
    let facts = ImportFacts {
        format: format_label(kind).into(),
        architecture: machine(kind, observed["architecture"].as_str().unwrap_or_default()).into(),
        entry: wire::parse_address(&observed["entry"]),
        image_base: wire::parse_address(&observed["image_base"]),
        size: reply["size"].as_u64(),
    };
    Ok((id.to_owned(), facts))
}

/// Zword's container kind as the user reads it.
pub fn format_label(kind: &str) -> String {
    match kind {
        "pe" => "PE".to_owned(),
        "elf" => "ELF".to_owned(),
        "macho" | "mach_o" => "Mach-O".to_owned(),
        "wasm" | "webassembly" => "WebAssembly".to_owned(),
        "dex" => "DEX".to_owned(),
        "class" | "jvm" | "java_class" => "Java class".to_owned(),
        "" => "Unknown format".to_owned(),
        // Read, but no program: a data file, an archive Zword can't open.
        "unknown" => "Not a program".to_owned(),
        other => wire::text::label(&other.to_ascii_uppercase()),
    }
}

/// What a file of `kind` runs on: a native image's architecture (unknown
/// when the engine names none); bytecode and containers run on no machine.
fn machine(kind: &str, architecture: &str) -> String {
    match (kind, architecture) {
        ("pe" | "elf" | "macho" | "mach_o" | "raw" | "", _) => architecture_label(architecture),
        (_, "") => String::new(),
        (_, architecture) => architecture_label(architecture),
    }
}

/// Zword's architecture as the user reads it.
pub fn architecture_label(architecture: &str) -> String {
    match architecture {
        "x86_64" | "amd64" | "x64" => "x64".to_owned(),
        "x86" | "i386" | "i686" => "x86".to_owned(),
        "aarch64" | "arm64" => "ARM64".to_owned(),
        "arm" => "ARM".to_owned(),
        "riscv64" => "RISC-V 64".to_owned(),
        "riscv32" => "RISC-V 32".to_owned(),
        // The PlayStation 2's Emotion Engine.
        "mips-r5900" => "R5900".to_owned(),
        "mips" | "mips32" | "mipsel" | "mips32le" | "mipsn32" | "mipsn32le" => "MIPS".to_owned(),
        "mips64" | "mips64le" => "MIPS64".to_owned(),
        "ppc" => "PowerPC".to_owned(),
        "ppc64" | "ppc64le" => "PowerPC 64".to_owned(),
        "sparc" => "SPARC".to_owned(),
        "sparcv9" => "SPARC64".to_owned(),
        "avr" => "AVR".to_owned(),
        "xtensa" | "xtensa_call0" => "Xtensa".to_owned(),
        "wasm32" | "wasm" => "Wasm".to_owned(),
        "" => "Unknown architecture".to_owned(),
        // A file that is no program has no machine to name.
        "unknown" => String::new(),
        other => wire::text::label(other),
    }
}

/// The place `target` names in binary `id`.
async fn resolve(client: &Client, id: &str, target: &Target) -> Result<Place, SharedString> {
    let failed = |error: CallError| SharedString::from(call_message(&error));
    if let Some(name) = &target.function {
        let reply = ready_reply(client, "find_function", json!({ "binary_id": id, "name": name })).await.map_err(failed)?;
        return place_from_find(&reply, name, target.address).map_err(SharedString::from);
    }
    let Some(address) = target.address else {
        return Ok(Place::default());
    };
    let reply = ready_reply(client, "function_at", json!({ "binary_id": id, "address": wire::hex(address) })).await;
    match reply {
        Ok(reply) => Ok(place_from_function_at(&reply, address)),
        // No function holds it (data, padding): the address alone.
        Err(CallError::Failed(_)) => Ok(Place { function: None, address: Some(address), name: None }),
        Err(error) => Err(failed(error)),
    }
}

/// `tool`'s reply once the engine is past preparing its index or being
/// busy: a binary just opened is still being swept, and a place asked of
/// it then is no place yet, not data.
async fn ready_reply(client: &Client, tool: &str, arguments: Value) -> Result<Value, CallError> {
    loop {
        let reply = client.call(tool, arguments.clone()).await;
        let wait = match &reply {
            Ok(value) => match wire::common::Status::parse(&value["status"]) {
                wire::common::Status::Preparing => Some(wire::settle::PREPARING_RETRY_MS),
                wire::common::Status::Busy => Some(value["retry_after_ms"].as_u64().unwrap_or(250).clamp(50, 5_000)),
                _ => None,
            },
            Err(_) => None,
        };
        match wait {
            Some(after_ms) => smol::Timer::after(std::time::Duration::from_millis(after_ms)).await,
            None => return reply,
        };
    }
}

/// The place of the function a `find_function` reply found for `name`
/// (`address` selected in it, else its start). A substring fallback is no
/// answer: the names it offers are said instead.
pub fn place_from_find(reply: &Value, name: &str, address: Option<u64>) -> Result<Place, String> {
    let matches = reply["matches"].as_array().map(Vec::as_slice).unwrap_or_default();
    let label = wire::text::label(name);
    if reply["match"] == "substring_fallback" {
        let similar: Vec<String> = matches.iter().filter_map(|row| row["name"].as_str()).take(5).map(wire::text::label).collect();
        return Err(match similar.is_empty() {
            true => format!("No function is named {label}."),
            false => format!("No function is named {label}; similar names: {}.", similar.join(", ")),
        });
    }
    // Code first: a function, then an import's thunk; an import's slot or
    // data only when nothing else has the name.
    let rank = |row: &Value| match row["kind"].as_str() {
        Some("function") => 0,
        Some("import_thunk") => 1,
        _ => 2,
    };
    let found = matches.iter().filter(|row| wire::parse_address(&row["address"]).is_some()).min_by_key(|row| rank(row));
    let Some(found) = found else {
        return Err(match reply["note"].as_str() {
            Some(note) => format!("No function is named {label}. {}", wire::text::label(note)),
            None => format!("No function is named {label}."),
        });
    };
    let start = wire::parse_address(&found["address"]);
    let shown = found["name"].as_str().map(|name| SharedString::from(wire::text::label(name)));
    Ok(Place { function: start, address: address.or(start), name: shown })
}

/// The place of `address` from a `function_at` reply: in its function,
/// or alone when no function holds it.
pub fn place_from_function_at(reply: &Value, address: u64) -> Place {
    let function = &reply["function"];
    let start = wire::parse_address(&function["address"]);
    let name =
        function["name"].as_str().or_else(|| function["shown_name"].as_str()).map(|name| SharedString::from(wire::text::label(name)));
    Place { function: start, address: Some(address), name: start.and(name) }
}

/// The stops Back and Forward walk, across binaries.
#[derive(Default)]
struct Trail {
    back: Vec<(BinaryKey, Stop)>,
    forward: Vec<(BinaryKey, Stop)>,
}

impl Trail {
    /// The most places kept each way.
    const MAX: usize = 100;

    /// A navigation left `from`: Back returns there; Forward's places are
    /// dropped.
    fn went(&mut self, from: (BinaryKey, Stop)) {
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > Self::MAX {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// The place to go back to; `current` becomes Forward's.
    fn back(&mut self, current: Option<(BinaryKey, Stop)>) -> Option<(BinaryKey, Stop)> {
        let to = self.back.pop()?;
        self.forward.extend(current);
        Some(to)
    }

    /// The place to go forward to; `current` becomes Back's.
    fn forward(&mut self, current: Option<(BinaryKey, Stop)>) -> Option<(BinaryKey, Stop)> {
        let to = self.forward.pop()?;
        self.back.extend(current);
        Some(to)
    }

    /// A binary closed: its places go.
    fn forget(&mut self, key: BinaryKey) {
        self.back.retain(|(at, _)| *at != key);
        self.forward.retain(|(at, _)| *at != key);
    }
}

/// Every project's session, for what reaches the Binary view from outside
/// a window (an agent's `binary_show`).
pub mod registry {
    use gpui_kit::*;

    use super::BinarySession;

    #[derive(Default)]
    struct Sessions(Vec<WeakEntity<BinarySession>>);

    impl Global for Sessions {}

    pub(super) fn add(session: WeakEntity<BinarySession>, cx: &mut App) {
        let sessions = &mut cx.default_global::<Sessions>().0;
        sessions.retain(|session| session.upgrade().is_some());
        sessions.push(session);
    }

    /// The live sessions.
    pub fn sessions(cx: &App) -> Vec<Entity<BinarySession>> {
        cx.try_global::<Sessions>().map(|sessions| sessions.0.iter().filter_map(WeakEntity::upgrade).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn at(function: u64, address: u64) -> Place {
        Place { function: Some(function), address: Some(address), name: None }
    }

    fn stop(function: u64, address: u64) -> Stop {
        Stop::Place(at(function, address))
    }

    #[test]
    fn back_and_forward_walk_the_places_left() {
        let mut trail = Trail::default();
        // At A, go to B, then to C (in another binary).
        trail.went((1, stop(0x10, 0x10)));
        trail.went((1, stop(0x20, 0x24)));
        assert_eq!(trail.back(Some((2, stop(0x30, 0x30)))), Some((1, stop(0x20, 0x24))), "back to B, where it was selected");
        assert_eq!(trail.back(Some((1, stop(0x20, 0x28)))), Some((1, stop(0x10, 0x10))));
        assert_eq!(trail.back(Some((1, stop(0x10, 0x10)))), None, "nothing before A");
        // Forward returns B with the selection it had when Back left it.
        assert_eq!(trail.forward(Some((1, stop(0x10, 0x10)))), Some((1, stop(0x20, 0x28))));
        // A new navigation drops what Forward had.
        trail.went((1, stop(0x20, 0x28)));
        assert!(trail.forward.is_empty());
        assert_eq!(trail.forward(None), None);
        // Closing binary 1 drops its places.
        trail.forget(1);
        assert!(trail.back.is_empty());
    }

    fn ready(key: BinaryKey) -> OpenBinary {
        OpenBinary {
            key,
            path: PathBuf::from(format!("/bin/{key}")),
            name: format!("{key}.exe").into(),
            load: Load::Ready,
            client: None,
            binary_id: None,
            facts: None,
            place: None,
            page: None,
            staged: None,
            waiters: Vec::new(),
            _opening: None,
            parent: None,
            string_use: None,
            pinned: None,
        }
    }

    #[test]
    fn navigating_selecting_and_walking_back_across_binaries() {
        let cx = gpui_test::TestAppContext::single();
        // Subscribers hear the events once the update is over.
        let (events, _session, _subscription) = cx.update(|cx| {
            let project = cx.new(Project::none);
            let session = cx.new(|cx| BinarySession::new(project, WeakEntity::new_invalid(), cx));
            let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let seen = events.clone();
            let subscription = cx.subscribe(&session, move |_, event: &SessionEvent, _| seen.borrow_mut().push(*event));
            session.update(cx, |session, cx| {
                session.binaries.extend([ready(1), ready(2)]);
                session.active = Some(1);
                session.navigate(1, at(0x10, 0x10), cx);
                assert!(!session.can_go_back(), "the first place leaves nothing to go back to");
                session.select(1, 0x14, cx);
                assert!(!session.can_go_back(), "moving the selection is no step");
                session.navigate(1, at(0x10, 0x14), cx);
                assert!(!session.can_go_back(), "going where it is already is no step");
                session.navigate(2, at(0x20, 0x20), cx);
                assert_eq!(session.active_key(), Some(2), "a place in another binary brings it to the front");
                session.back(cx);
                assert_eq!(session.active_key(), Some(1));
                assert_eq!(session.get(1).unwrap().place, Some(at(0x10, 0x14)), "back where it was, selection and all");
                assert!(session.can_go_forward() && !session.can_go_back());
                session.forward(cx);
                assert_eq!((session.active_key(), session.get(2).unwrap().place.clone()), (Some(2), Some(at(0x20, 0x20))));
                // A page (the Overview) is a stop too: Back leaves it for the place.
                session.navigate_page(2, Page::new("overview"), cx);
                assert_eq!(session.current(), Some((2, Stop::Page(Page::new("overview")))));
                session.back(cx);
                assert_eq!(session.current(), Some((2, Stop::Place(at(0x20, 0x20)))), "the place is kept under the page");
                session.forward(cx);
                assert_eq!(session.get(2).unwrap().page, Some(Page::new("overview")));
                session.back(cx);
                session.close(2, cx);
                assert_eq!(session.active_key(), Some(1), "the other binary comes to the front");
                assert!(session.can_go_back(), "binary 1's places stay on the trail");
                session.close(1, cx);
                assert!(session.is_empty() && session.active().is_none() && !session.can_go_back());
            });
            (events, session, subscription)
        });
        assert_eq!(
            *events.borrow(),
            [
                SessionEvent::Navigated(1),
                SessionEvent::Selected(1),
                SessionEvent::Activated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Activated(1),
                SessionEvent::Navigated(1),
                SessionEvent::Activated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Navigated(2),
                SessionEvent::Closed(2),
                SessionEvent::Activated(1),
                SessionEvent::Closed(1),
            ]
        );
    }

    #[test]
    fn the_trail_keeps_no_doubles_and_a_bounded_past() {
        let mut trail = Trail::default();
        trail.went((1, stop(1, 1)));
        trail.went((1, stop(1, 1)));
        assert_eq!(trail.back.len(), 1);
        for ix in 0..(Trail::MAX as u64 + 20) {
            trail.went((1, stop(ix + 2, ix + 2)));
        }
        assert_eq!(trail.back.len(), Trail::MAX);
        assert_eq!(trail.back.last(), Some(&(1, stop(Trail::MAX as u64 + 21, Trail::MAX as u64 + 21))));
    }

    #[test]
    fn a_name_resolves_to_code_before_imports() {
        let reply = json!({"status": "complete", "match": "exact", "matches": [
            {"name": "open_file", "kind": "import", "address": "0x100008010"},
            {"name": "open_file", "kind": "import_thunk", "address": "0x100001400"},
        ]});
        let place = place_from_find(&reply, "open_file", None).unwrap();
        assert_eq!(place, Place { function: Some(0x100001400), address: Some(0x100001400), name: Some("open_file".into()) });

        let reply = json!({"match": "exact", "matches": [{"name": "main", "kind": "function", "address": "0x401000"}]});
        assert_eq!(place_from_find(&reply, "main", Some(0x401010)).unwrap().address, Some(0x401010), "the address asked for is selected");
    }

    #[test]
    fn a_name_that_is_not_there_says_so() {
        let reply = json!({"match": "substring_fallback", "matches": [
            {"name": "parse_header_v2", "kind": "function", "address": "0x1"},
        ]});
        assert_eq!(
            place_from_find(&reply, "parse_header", None).unwrap_err(),
            "No function is named parse_header; similar names: parse_header_v2."
        );
        let reply = json!({"match": "exact", "matches": [], "note": "No function, import, or named address has this name."});
        assert_eq!(
            place_from_find(&reply, "nope", None).unwrap_err(),
            "No function is named nope. No function, import, or named address has this name."
        );
    }

    #[test]
    fn an_address_lands_in_its_function() {
        let reply = json!({"function": {"address": "0x100005384", "end": "0x1000064a3"}, "match": "body"});
        assert_eq!(place_from_function_at(&reply, 0x100005566), at(0x100005384, 0x100005566));
        let reply = json!({"status": "not_found"});
        assert_eq!(place_from_function_at(&reply, 0x10), Place { function: None, address: Some(0x10), name: None });
    }

    #[test]
    fn imports_give_the_facts_the_bars_show() {
        let reply = json!({"binary_id": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "observed": {
            "architecture": "x86_64", "entry": "0x100001300", "image_base": "0x100000000", "kind": "pe"}, "size": 65536, "status": "complete"});
        let (id, facts) = import_reply(&reply).unwrap();
        assert!(id.starts_with("0123"));
        assert_eq!(
            facts,
            ImportFacts {
                format: "PE".into(),
                architecture: "x64".into(),
                entry: Some(0x100001300),
                image_base: Some(0x100000000),
                size: Some(65536)
            }
        );
        let refused = json!({"status": "failed", "message": "not a supported container"});
        assert_eq!(import_reply(&refused).unwrap_err(), "not a supported container");
    }
}
