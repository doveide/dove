//! Language servers for the editor, for every language in the server
//! registry (`dove_lsp::registry`): clangd for C/C++, rust-analyzer, gopls,
//! typescript-language-server, pyright (or pylsp), the JSON, CSS and HTML
//! servers, yaml-language-server, taplo, marksman and more.
//!
//! One server runs per language and workspace root, started the first time
//! a matching file opens (found as `dove_lsp::locate` says: the user's path,
//! dove's own install, then PATH and the usual install folders) and
//! restarted with backoff when it crashes. A language whose server is
//! missing offers to install it ([`installs`]); one switched off in
//! Settings gets none. File panes [`attach`] their editors: edits go to the
//! server as incremental `didChange`s, saves as `didSave`, and the editor
//! gets hover, go to definition, completion and code actions from it; the
//! file pane asks it for references, type definitions, implementations,
//! renames, formatting, signature help and the file's symbols. What
//! the server reports lands in the problems store under the tool that said
//! it (`clangd`, `clang-tidy`, `rustc`, …).
//!
//! A view that shows a file without an editor (the diff) can [`hold`] it
//! open and ask about it by position. An editor always comes first: while
//! one shows the file the server has the editor's text, and a held text
//! only stands when no editor does.
//!
//! Positions: the editor counts columns in characters, a server in whatever
//! was negotiated (UTF-8 bytes for clangd). Everything handed to the editor
//! is converted to characters here.
//!
//! Agents ask the same servers through their `lsp` tool ([`agent`]).

mod agent;
mod edits;
pub mod file_renames;
pub mod installs;
mod outline;
mod signature;
pub(crate) mod suggest;
mod symbols;
mod words;

pub use agent::serve_agents;
pub use edits::RenameTarget;
pub use outline::OutlineSymbol;
pub use signature::Signature;
pub use symbols::Symbol;

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

/// How long a language server stays warm after its last open file or agent hold
/// closes before Dove shuts it down to reclaim memory.
const IDLE_SHUTDOWN: Duration = Duration::from_secs(180);

use anyhow::{Result, anyhow};
use dove_build::{Diagnostic, Related, Severity};
use dove_lsp::{
    ApplyEditRequest, Backoff, Client, Event, LanguageServer, PositionEncoding, ServerConfig, ServerInfo,
    install::{Blocked, Plan},
    locate::{self, Custom, Found, Machine},
    lsp_types as lsp, path_to_uri,
    registry::{Language, Server, registry},
    uri_to_path,
};
use dove_os::paths::same_path;
use gpui_kit::component::input::{
    CodeActionProvider, CompletionProvider, DefinitionProvider, EditorState, HoverProvider, InputEdit, InputEditsEvent, Rope, RopeExt as _,
    ShowCompletions, ShowDocumentHandler,
};
use gpui_kit::*;

use crate::{
    panes::{language_for, problems},
    shell::indent::Indent,
    toolchains,
    workspace::Workspace,
};

/// Where a server is, for the status pill and the Toolchains page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerStatus {
    /// Looking for the program.
    Detecting,
    /// Not installed.
    Missing,
    Starting,
    Running,
    /// Crashed; starting again.
    Restarting,
    /// Crashed too often, or could not start.
    Failed(String),
    Stopped,
    /// Switched off in Settings.
    Disabled,
}

/// A file's server as the sidebar's Outline describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerNow {
    /// "rust-analyzer".
    pub name: &'static str,
    pub status: ServerStatus,
    /// What it says it is busy with: "Indexing: 412/680 (dove_git) 60%".
    pub work: Vec<String>,
    /// Still loading the project: its answers are incomplete until then.
    pub loading: bool,
}

impl ServerStatus {
    /// A word for the Toolchains page.
    pub fn label(&self) -> &'static str {
        match self {
            ServerStatus::Detecting | ServerStatus::Starting => "starting",
            ServerStatus::Missing => "missing",
            ServerStatus::Running => "running",
            ServerStatus::Restarting => "restarting",
            ServerStatus::Failed(_) => "failed",
            ServerStatus::Stopped => "stopped",
            ServerStatus::Disabled => "off",
        }
    }
}

/// An open file the server knows about.
struct Doc {
    path: PathBuf,
    uri: lsp::Uri,
    language_id: &'static str,
    version: i32,
    /// Editors showing the file. The first is the one kept in sync.
    editors: Vec<DocEditor>,
    /// The text the server has, while it runs.
    synced: Option<Rope>,
    /// The text a view holds the file open with, and how many do.
    held: Option<Held>,
}

struct Held {
    text: Rope,
    holds: usize,
}

struct DocEditor {
    id: EntityId,
    editor: WeakEntity<EditorState>,
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
}

/// An editor showing a file no server covers, offered the open documents'
/// words as completions.
struct PlainDoc {
    path: PathBuf,
    language_id: &'static str,
    editor: WeakEntity<EditorState>,
}

/// One server, for one language and workspace root.
struct Entry {
    language: &'static Language,
    root: PathBuf,
    /// The server that was found.
    spec: Option<&'static Server>,
    /// Where it was found.
    found: Option<Found>,
    /// While it is missing: what installing it takes, or why dove can't.
    offer: Option<(&'static Server, Result<Plan, Blocked>)>,
    status: ServerStatus,
    server: Option<LanguageServer>,
    info: Option<Arc<ServerInfo>>,
    /// "clangd 22" while it runs.
    label: Option<SharedString>,
    /// By URI.
    docs: HashMap<String, Doc>,
    /// The server's own diagnostics by URI, for code action requests.
    diagnostics: HashMap<String, Vec<lsp::Diagnostic>>,
    /// Bumped per URI on every publish, so a slow conversion of an older one
    /// can't overwrite a newer one.
    published: HashMap<String, u64>,
    /// Finding the program; it starts the server when done.
    _detect: Option<Task<()>>,
    /// Feeding the server's events to the store.
    _events: Option<Task<()>>,
    /// Shuts the server down after [`LspStore::idle_timeout`] with no open
    /// editors or holds.
    idle_shutdown: Option<Task<()>>,
}

impl Entry {
    fn is_active(&self) -> bool {
        self.server.is_some()
            || self._detect.is_some()
            || matches!(self.status, ServerStatus::Detecting | ServerStatus::Starting | ServerStatus::Running | ServerStatus::Restarting)
    }

    fn has_live_docs(&self) -> bool {
        self.docs.values().any(|doc| doc.held.is_some() || doc.editors.iter().any(|editor| editor.editor.upgrade().is_some()))
    }

    /// Whether any live document for this server is held (diff/agent) or open
    /// in a currently shown workspace. Editors kept alive inside hidden
    /// background projects do not prevent idle hibernation.
    fn has_foreground_docs(&self, cx: &App) -> bool {
        self.docs.values().any(|doc| {
            doc.held.is_some()
                || doc
                    .editors
                    .iter()
                    .any(|editor| editor.editor.upgrade().is_some() && crate::projects::is_shown(editor.workspace.entity_id(), cx))
        })
    }

    fn is_needed(&self, cx: &App) -> bool {
        self.has_foreground_docs(cx) || crate::notify::tray::has_active_agents_in(&self.root, cx)
    }

    fn prune_dead_docs(&mut self) {
        self.docs.retain(|_, doc| {
            doc.editors.retain(|editor| editor.editor.upgrade().is_some());
            doc.held.is_some() || !doc.editors.is_empty()
        });
    }

    fn running(&self) -> Option<(Client, Arc<ServerInfo>)> {
        let client = self.server.as_ref()?.client()?;
        let info = self.info.clone().or_else(|| client.info())?;
        Some((client, info))
    }

    fn encoding(&self) -> PositionEncoding {
        self.info.as_ref().map(|info| info.encoding).unwrap_or_default()
    }

    /// The server's name: the one found, else the language's first.
    fn name(&self) -> &'static str {
        self.spec.or_else(|| registry().servers_of(self.language).next()).map_or(self.language.id.as_str(), |server| server.id.as_str())
    }

    /// Its share of the problems store.
    fn origin(&self) -> &'static str {
        self.language.origin.as_str()
    }
}

/// Every language server dove runs, and the files open in each.
pub struct LspStore {
    entries: Vec<Entry>,
    /// By entry: where an agent running a code action's command wants the
    /// server's edits, to write them itself.
    agent_edits: HashMap<usize, smol::channel::Sender<ApplyEditRequest>>,
    /// By editor: those showing files no server covers.
    plain: HashMap<EntityId, PlainDoc>,
    /// Grace period before an unused server is shut down.
    idle_timeout: Duration,
}

impl Default for LspStore {
    fn default() -> Self {
        Self { entries: Vec::new(), agent_edits: HashMap::new(), plain: HashMap::new(), idle_timeout: IDLE_SHUTDOWN }
    }
}

struct LspGlobal(Entity<LspStore>);

impl Global for LspGlobal {}

/// The app's language servers (created on first use).
pub fn store(cx: &mut App) -> Entity<LspStore> {
    if let Some(global) = cx.try_global::<LspGlobal>() {
        return global.0.clone();
    }
    let store = cx.new(|_| LspStore::default());
    let weak = store.downgrade();
    cx.on_app_quit(move |cx| {
        if let Some(store) = weak.upgrade() {
            store.update(cx, |store, _| store.shutdown_all());
        }
        async {}
    })
    .detach();
    cx.set_global(LspGlobal(store.clone()));
    store
}

/// Shut down all language servers while no windows are open and no agents are
/// actively working (e.g. macOS idle in the Dock, or paused in the tray).
/// Reopening a file restarts its server lazily via [`LspStore::entry_for`].
pub fn shutdown_idle(cx: &mut App) {
    let Some(store) = cx.try_global::<LspGlobal>().map(|global| global.0.clone()) else {
        return;
    };
    store.update(cx, |store, cx| store.stop_all(cx));
}

/// Shut down language servers rooted inside `root` when the project has been
/// closed, unless another window still holds `root` open or an active agent is
/// working inside it.
pub fn shutdown_project(root: &Path, cx: &mut App) {
    if crate::projects::open_roots(cx).iter().any(|open| same_path(open, root)) {
        return;
    }
    if crate::notify::tray::has_active_agents_in(root, cx) {
        return;
    }
    let Some(store) = cx.try_global::<LspGlobal>().map(|global| global.0.clone()) else {
        return;
    };
    store.update(cx, |store, cx| store.stop_project(root, cx));
}

/// Re-evaluate which language servers belong to a currently shown project:
/// background-only servers start their idle shutdown timer, and hibernated
/// servers whose project just came back into view restart transparently.
pub fn refresh_visibility(cx: &mut App) {
    let Some(store) = cx.try_global::<LspGlobal>().map(|global| global.0.clone()) else {
        return;
    };
    store.update(cx, |store, cx| store.refresh_visibility(cx));
}

/// The state of `language`'s server, for the Toolchains page: running if
/// any instance runs. `None` until a file needed it.
pub fn language_status(language: &str, cx: &App) -> Option<ServerStatus> {
    let store = cx.try_global::<LspGlobal>()?.0.read(cx);
    let mut statuses = store.entries.iter().filter(|entry| entry.language.id == language).map(|entry| entry.status.clone());
    let first = statuses.next()?;
    Some(if first == ServerStatus::Running { first } else { statuses.find(|status| *status == ServerStatus::Running).unwrap_or(first) })
}

/// `path` was rewritten on disk without an editor (Changes resolved a
/// conflict in it): its servers hear it was saved, so those that check the
/// project on save (rust-analyzer's cargo check) check again and what they
/// said about the old text goes.
pub fn written(path: &Path, cx: &App) {
    let Some(store) = cx.try_global::<LspGlobal>().map(|global| global.0.clone()) else {
        return;
    };
    let Some(language) = registry().language_for_path(path) else {
        return;
    };
    let store = store.read(cx);
    for entry in store.entries.iter().filter(|entry| entry.language.id == language.id && path.starts_with(&entry.root)) {
        if let Some((client, _)) = entry.running() {
            let _ = client.did_save(path_to_uri(path), None);
        }
    }
}

/// What the user set for `language` in Settings.
fn language_settings(language: &str) -> crate::settings::LanguageServerSettings {
    crate::settings::language_servers().get(language).cloned().unwrap_or_default()
}

/// The folder `language`'s server works in for `path`: the project's for a
/// file in it, else the nearest folder above the file holding one of the
/// language's root markers (`Cargo.toml`, `package.json`), else the
/// project's.
fn server_root(language: &Language, path: &Path, project: &Path) -> PathBuf {
    if dove_os::paths::within(project, path) || same_path(project, path) {
        return project.to_path_buf();
    }
    let markers: Vec<&str> = registry().servers_of(language).flat_map(|server| server.root_markers.iter().map(String::as_str)).collect();
    path.ancestors()
        .skip(1)
        .find(|dir| markers.iter().any(|marker| dir.join(marker).exists()))
        .map_or_else(|| project.to_path_buf(), Path::to_path_buf)
}

/// The `languageId` `didOpen` gives the server for `path`.
fn document_id(language: &'static Language, path: &Path) -> &'static str {
    language.document_id(&path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default())
}

/// The language servers, their install bars and installs, for the
/// automation's `state`.
#[cfg(automation)]
pub fn automation_state(cx: &App) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = cx
        .try_global::<LspGlobal>()
        .map(|global| {
            global
                .0
                .read(cx)
                .entries
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "language": entry.language.id,
                        "server": entry.name(),
                        "root": entry.root,
                        "status": entry.status.label(),
                        "label": entry.label.as_ref().map(SharedString::as_ref),
                        "diagnostics": entry.diagnostics.values().map(Vec::len).sum::<usize>(),
                        "program": entry.found.as_ref().map(|found| &found.program),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let jobs: Vec<serde_json::Value> = installs::try_installs(cx).map(|installs| installs.read(cx).automation_state()).unwrap_or_default();
    serde_json::json!({
        "servers": entries,
        "bars": crate::chrome::server_bar::automation_state(),
        "installs": jobs,
    })
}

/// Start serving `editor`, showing `path` in the project at `root`. `None`
/// when no server covers the file's language (or it is switched off): the
/// editor then completes the words of the open documents.
pub fn attach(
    editor: &Entity<EditorState>,
    path: &Path,
    root: &Path,
    workspace: WeakEntity<Workspace>,
    window: &Window,
    cx: &mut App,
) -> Option<LspDocument> {
    let store = store(cx);
    let editor_id = editor.entity_id();
    let Some(language) = registry().language_for_path(path).filter(|language| language_settings(&language.id).enabled) else {
        attach_plain(&store, editor, path, language_for(path), cx);
        return None;
    };
    let language_id = document_id(language, path);
    let root = server_root(language, path, root);
    store.update(cx, |store, _| store.plain.remove(&editor_id));
    let uri = path_to_uri(path);
    let uri_key = uri.as_str().to_owned();
    let doc_editor = DocEditor { id: editor_id, editor: editor.downgrade(), window: window.window_handle(), workspace };
    let key = store.update(cx, |store, cx| store.open(language, &root, path, uri.clone(), language_id, doc_editor, cx));

    let weak = store.downgrade();
    let edits = {
        let weak = weak.clone();
        let uri_key = uri_key.clone();
        cx.subscribe(editor, move |editor, event: &InputEditsEvent, cx| {
            let _ = weak.update(cx, |store, _| store.edited(key, &uri_key, &editor, event.edits()));
        })
    };
    // Detached: the editor is released after the pane (and this document)
    // are gone, and that is when the server must hear of it.
    {
        let weak = weak.clone();
        let uri_key = uri_key.clone();
        cx.observe_release(editor, move |_, cx| {
            let _ = weak.update(cx, |store, cx| store.close(key, &uri_key, editor_id, cx));
        })
        .detach();
    }
    Some(LspDocument {
        provider: Rc::new(DocProvider { store: weak, key, uri, uri_key, path: path.to_path_buf(), language_id }),
        _link: Link::Editor { _edits: edits },
    })
}

/// `editor` shows `path`, which no server covers: register it for word
/// completion and give it the words provider.
fn attach_plain(store: &Entity<LspStore>, editor: &Entity<EditorState>, path: &Path, language_id: &'static str, cx: &mut App) {
    let editor_id = editor.entity_id();
    let fresh = store.update(cx, |store, _| {
        store.plain.insert(editor_id, PlainDoc { path: path.to_path_buf(), language_id, editor: editor.downgrade() }).is_none()
    });
    // Once per editor (a renamed file registers again).
    if fresh {
        let weak = store.downgrade();
        cx.observe_release(editor, move |_, cx| {
            let _ = weak.update(cx, |store, _| store.plain.remove(&editor_id));
        })
        .detach();
    }
    let provider = Rc::new(WordsProvider { store: store.downgrade(), path: path.to_path_buf(), language_id });
    install_completion_only(editor, provider, cx);
}

/// Hold `path` open at its language server with `text`, for a view that
/// shows the file without an editor and asks about it by position
/// ([`LspDocument::hover`], [`LspDocument::definitions`]). `None` when no
/// server covers the file's language. The server has `text` only while no
/// editor shows the file, so ask [`LspDocument::has_text`] first. The file
/// closes at the server when the returned document is dropped (unless an
/// editor still shows it).
pub fn hold(path: &Path, root: &Path, text: Rope, cx: &mut App) -> Option<LspDocument> {
    let language = registry().language_for_path(path).filter(|language| language_settings(&language.id).enabled)?;
    let language_id = document_id(language, path);
    let root = server_root(language, path, root);
    let store = store(cx);
    let uri = path_to_uri(path);
    let uri_key = uri.as_str().to_owned();
    let key = store.update(cx, |store, cx| store.hold(language, &root, path, uri.clone(), language_id, text, cx));
    let weak = store.downgrade();
    // Letting go needs the app, which a drop does not have: the hold is an
    // entity, and its release says so.
    let hold = cx.new(|_| Hold);
    {
        let weak = weak.clone();
        let uri_key = uri_key.clone();
        cx.observe_release(&hold, move |_, cx| {
            let _ = weak.update(cx, |store, cx| store.release(key, &uri_key, true, cx));
        })
        .detach();
    }
    Some(LspDocument {
        provider: Rc::new(DocProvider { store: weak, key, uri, uri_key, path: path.to_path_buf(), language_id }),
        _link: Link::Held { _hold: hold },
    })
}

/// A file pane's link to its language server. Dropping it stops edits
/// from being sent; the server closes the document with the editor. For a
/// file held open without an editor ([`hold`]), dropping it lets go.
pub struct LspDocument {
    provider: Rc<DocProvider>,
    _link: Link,
}

impl LspDocument {
    /// A document of no server, for tests of what only holds one: every
    /// request it is asked for comes back empty.
    #[cfg(test)]
    pub(crate) fn detached(path: &str, cx: &mut App) -> Self {
        let path = PathBuf::from(path);
        let uri = path_to_uri(&path);
        let provider = Rc::new(DocProvider {
            store: WeakEntity::new_invalid(),
            key: 0,
            uri_key: uri.as_str().to_owned(),
            uri,
            path,
            language_id: "c",
        });
        Self { provider, _link: Link::Held { _hold: cx.new(|_| Hold) } }
    }
}

/// What keeps a document open.
enum Link {
    /// An editor's edits, forwarded.
    Editor {
        _edits: Subscription,
    },
    Held {
        _hold: Entity<Hold>,
    },
}

/// One [`hold`] on a file; its release lets go.
struct Hold;

/// One place a symbol is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub path: PathBuf,
    /// 1-based.
    pub line: u32,
    /// 1-based, in characters.
    pub col: u32,
    /// The line's text, trimmed.
    pub text: String,
}

impl LspDocument {
    /// "clangd 22" while the server runs, with active indexing/loading status
    /// ("rust-analyzer · Indexing: 33%") when the server is still busy.
    pub fn status_label(&self, cx: &App) -> Option<SharedString> {
        let store = cx.try_global::<LspGlobal>()?.0.read(cx);
        let entry = store.entries.get(self.provider.key)?;
        let base = entry.label.as_deref()?;
        let client = entry.server.as_ref().and_then(LanguageServer::client);
        let work = client.as_ref().map(Client::progress).unwrap_or_default();
        let loading = client.as_ref().and_then(Client::quiescent) == Some(false);
        Some(format_status_label(base, &work, loading))
    }

    /// The server's name, running or not.
    pub fn server_name(&self, cx: &App) -> Option<&'static str> {
        let store = cx.try_global::<LspGlobal>()?.0.read(cx);
        store.entries.get(self.provider.key).map(Entry::name)
    }

    /// While the file's server isn't installed: its language, the server
    /// dove would install, and what installing it takes (or why dove can't).
    pub fn missing(&self, cx: &App) -> Option<MissingServer> {
        let store = cx.try_global::<LspGlobal>()?.0.read(cx);
        let entry = store.entries.get(self.provider.key)?;
        if entry.status != ServerStatus::Missing {
            return None;
        }
        let (server, offer) = entry.offer.clone()?;
        Some(MissingServer { language: entry.language, server, offer })
    }

    /// The file was written to disk.
    pub fn saved(&self, cx: &mut App) {
        let Some(store) = self.provider.store.upgrade() else {
            return;
        };
        let key = self.provider.key;
        let uri_key = self.provider.uri_key.clone();
        store.update(cx, |store, cx| store.saved(key, &uri_key, cx));
    }

    /// `editor` shows another file from now on (the files block renamed
    /// this one): the server closes this file for it. Attach the new path
    /// after, and drop this document.
    pub fn detach(&self, editor: &Entity<EditorState>, cx: &mut App) {
        let Some(store) = self.provider.store.upgrade() else {
            return;
        };
        let key = self.provider.key;
        let uri_key = self.provider.uri_key.clone();
        let editor_id = editor.entity_id();
        store.update(cx, |store, cx| store.close(key, &uri_key, editor_id, cx));
    }

    /// The fixes and refactorings for `range` (bytes in `rope`), preferred
    /// fixes first.
    pub fn code_actions(&self, rope: &Rope, range: Range<usize>, cx: &mut App) -> Task<Result<Vec<lsp::CodeAction>>> {
        self.provider.code_actions_for(rope, range, cx)
    }

    /// Apply a code action: resolve it if needed, apply its edit, run its command.
    pub fn perform(&self, action: lsp::CodeAction, cx: &mut App) -> Task<Result<()>> {
        self.provider.perform(action, cx)
    }

    /// What the server says about the symbol at `offset` (bytes in `rope`),
    /// its range in characters.
    pub fn hover(&self, rope: &Rope, offset: usize, window: &mut Window, cx: &mut App) -> Task<Result<Option<lsp::Hover>>> {
        self.provider.hover(rope, offset, window, cx)
    }

    /// Whether the running server has exactly `text` for this file, so that
    /// positions in it mean the same to both.
    pub fn has_text(&self, text: &Rope, cx: &App) -> bool {
        self.provider
            .store
            .upgrade()
            .and_then(|store| {
                store
                    .read(cx)
                    .entries
                    .get(self.provider.key)?
                    .docs
                    .get(&self.provider.uri_key)?
                    .synced
                    .as_ref()
                    .map(|synced| synced == text)
            })
            .unwrap_or(false)
    }

    /// Where the symbol at `offset` (bytes in `rope`) is defined, in
    /// characters.
    pub fn definitions(&self, rope: &Rope, offset: usize, window: &mut Window, cx: &mut App) -> Task<Result<Vec<lsp::LocationLink>>> {
        self.provider.definitions(rope, offset, window, cx)
    }

    /// Whether the server finds references.
    pub fn has_references(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| info.has_references())
    }

    /// Every reference to the symbol at `offset` (bytes in `rope`), the
    /// declaration included, by file and line.
    pub fn references(&self, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Vec<Reference>>> {
        self.provider.references_at(rope, offset, cx)
    }

    /// Whether the server answers `goto`.
    pub fn has_goto(&self, goto: Goto, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| goto.supported(&info))
    }

    /// Where the type of the symbol at `offset` (bytes in `rope`) is
    /// defined, or where it is implemented, by file and line.
    pub fn goto(&self, goto: Goto, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Vec<Reference>>> {
        self.provider.goto(goto, rope, offset, cx)
    }

    /// Whether the server renames symbols.
    pub fn has_rename(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| info.has_rename())
    }

    /// What a rename at `offset` (bytes in `rope`) would rename, as the
    /// server says (`textDocument/prepareRename`) or, from one that doesn't,
    /// the word there. `None`: nothing there can be renamed.
    pub fn prepare_rename(&self, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Option<RenameTarget>>> {
        self.provider.prepare_rename(rope, offset, cx)
    }

    /// Rename `target` (in `rope`) to `new_name` in every file: in the
    /// editors of the open ones, on disk for the rest. Resolves with how
    /// many files changed.
    pub fn rename(&self, rope: &Rope, target: &RenameTarget, new_name: String, cx: &mut App) -> Task<Result<usize>> {
        self.provider.rename(rope, target, new_name, cx)
    }

    /// Whether the server lists the file's symbols.
    pub fn has_symbols(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| info.has_document_symbols())
    }

    /// Whether the file's server is up (started and answering).
    pub fn is_running(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some()
    }

    /// The file's symbols, in the server's order.
    pub fn symbols(&self, cx: &mut App) -> Task<Result<Vec<Symbol>>> {
        self.provider.symbols(cx)
    }

    /// The file's symbols as a tree, for the sidebar's Outline.
    pub fn outline(&self, cx: &mut App) -> Task<Result<Vec<OutlineSymbol>>> {
        self.provider.outline(cx)
    }

    /// Where the file's server is: its name, its state, what it says it is
    /// busy with (`$/progress`) and whether it is still loading the
    /// project (its answers are incomplete until then).
    pub fn server_now(&self, cx: &App) -> Option<ServerNow> {
        let store = cx.try_global::<LspGlobal>()?.0.read(cx);
        let entry = store.entries.get(self.provider.key)?;
        let client = entry.server.as_ref().and_then(LanguageServer::client);
        Some(ServerNow {
            name: entry.name(),
            status: entry.status.clone(),
            work: client.as_ref().map(Client::progress).unwrap_or_default(),
            loading: client.as_ref().and_then(Client::quiescent) == Some(false),
        })
    }

    /// Look for the file's server again and start it (the Outline's Restart
    /// after it stopped).
    pub fn restart(&self, cx: &mut App) {
        let Some(store) = self.provider.store.upgrade() else {
            return;
        };
        let key = self.provider.key;
        store.update(cx, |store, cx| {
            if let Some(language) = store.entries.get(key).map(|entry| entry.language.id.clone()) {
                store.refresh(Some(&language), None, cx);
            }
        });
    }

    /// What the file's server wrote to stderr, oldest line first (the
    /// Outline's Show log).
    pub fn server_log(&self, cx: &App) -> Vec<String> {
        let Some(store) = cx.try_global::<LspGlobal>() else {
            return Vec::new();
        };
        let entry = store.0.read(cx).entries.get(self.provider.key);
        entry.and_then(|entry| entry.server.as_ref()).map(LanguageServer::log).unwrap_or_default()
    }

    /// Whether the server formats documents.
    pub fn has_formatting(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| info.has_formatting())
    }

    /// Format the file as the server would (`textDocument/formatting`): its
    /// edits land in the editor as one undo step. Resolves with whether
    /// there was anything to change.
    /// `indent` is the file pane's (`shell::indent::indent_of`): the server
    /// is asked to keep it rather than impose its own default.
    pub fn format(&self, indent: Indent, cx: &mut App) -> Task<Result<bool>> {
        self.provider.formatting(None, indent, cx)
    }

    /// Whether the server can format a part of a file (Format Selection):
    /// by itself (`rangeFormatting`), or by formatting the whole file and
    /// keeping only that part's edits (rust-analyzer with stable rustfmt).
    pub fn has_range_formatting(&self, cx: &App) -> bool {
        self.provider.running(cx).is_some_and(|(_, info)| info.has_range_formatting() || info.has_formatting())
    }

    /// Format the bytes `range` of the file as the server would, one undo
    /// step like `format`. Resolves with whether there was anything to
    /// change.
    pub fn format_range(&self, range: std::ops::Range<usize>, indent: Indent, cx: &mut App) -> Task<Result<bool>> {
        self.provider.formatting(Some(range), indent, cx)
    }

    /// The characters that open signature help and those that ask again
    /// while it shows; `None` from a server without it.
    pub fn signature_triggers(&self, cx: &App) -> Option<(Vec<String>, Vec<String>)> {
        let (_, info) = self.provider.running(cx).filter(|(_, info)| info.has_signature_help())?;
        Some((info.signature_triggers().to_vec(), info.signature_retriggers().to_vec()))
    }

    /// The signature of the call around `offset` (bytes in `rope`), with
    /// the parameter being typed; `None` outside a call. `trigger` is the
    /// character typed that asks, `retrigger` whether help already shows.
    pub fn signature_help(
        &self,
        rope: &Rope,
        offset: usize,
        trigger: Option<char>,
        retrigger: bool,
        cx: &mut App,
    ) -> Task<Result<Option<Signature>>> {
        self.provider.signature_help(rope, offset, trigger, retrigger, cx)
    }
}

/// The places the server goes to from a symbol, besides its definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goto {
    /// `textDocument/typeDefinition`
    TypeDefinition,
    /// `textDocument/implementation`
    Implementation,
}

impl Goto {
    fn supported(self, info: &ServerInfo) -> bool {
        match self {
            Goto::TypeDefinition => info.has_type_definition(),
            Goto::Implementation => info.has_implementation(),
        }
    }
}

/// What a failed request says to the user: a server's own message without
/// the protocol's error code, anything else in full.
pub fn error_text(err: &anyhow::Error) -> String {
    match err.downcast_ref::<dove_lsp::Error>() {
        Some(dove_lsp::Error::Server { message, .. }) => message.clone(),
        _ => format!("{err:#}"),
    }
}

/// The symbols matching `query` in the project at `root`, from every
/// running server there that finds symbols by name (`workspace/symbol`).
/// `None` when no such server runs.
pub fn project_symbols(root: &Path, query: &str, cx: &mut App) -> Option<Task<Result<Vec<Symbol>>>> {
    let store = cx.try_global::<LspGlobal>()?.0.read(cx);
    let requests: Vec<_> = store
        .entries
        .iter()
        .filter(|entry| entry.root.starts_with(root) || root.starts_with(&entry.root))
        .filter_map(Entry::running)
        .filter(|(_, info)| info.has_workspace_symbols())
        .map(|(client, info)| (client.workspace_symbols(query.to_owned()), info))
        .collect();
    if requests.is_empty() {
        return None;
    }
    Some(cx.background_executor().spawn(async move {
        let mut symbols = Vec::new();
        let mut failed = None;
        let asked = requests.len();
        for (request, info) in requests {
            match request.await {
                Ok(response) => symbols.extend(symbols::of_workspace(response, info.encoding)),
                Err(err) => {
                    log::debug!("{}: workspace/symbol: {err}", info.name);
                    failed = Some(err);
                }
            }
        }
        // One server's failure is the answer only when it was the only one.
        match failed {
            Some(err) if asked == 1 => Err(err.into()),
            _ => Ok(symbols),
        }
    }))
}

/// A language whose server isn't installed, and the offer to install it.
#[derive(Clone, Debug)]
pub struct MissingServer {
    pub language: &'static Language,
    pub server: &'static Server,
    pub offer: Result<Plan, Blocked>,
}

impl LspStore {
    /// An existing server entry for `language` matching `root` exactly, or
    /// covering `path` (so opening a file inside an already-open workspace's
    /// member crate reuses that server instead of starting a second one).
    fn find_entry(&self, language: &'static Language, root: &Path, path: Option<&Path>) -> Option<usize> {
        self.entries.iter().position(|entry| std::ptr::eq(entry.language, language) && same_path(&entry.root, root)).or_else(|| {
            let path = path?;
            self.entries.iter().position(|entry| std::ptr::eq(entry.language, language) && dove_os::paths::within(&entry.root, path))
        })
    }

    /// The server for `language` at `root` (or an existing server for
    /// `language` whose root already covers `path`, so opening a file in a
    /// member crate never starts a second server), looked for and started the
    /// first time.
    fn entry_for(&mut self, language: &'static Language, root: &Path, path: Option<&Path>, cx: &mut Context<Self>) -> usize {
        if let Some(key) = self.find_entry(language, root, path) {
            self.cancel_idle(key);
            if self.entries[key].status == ServerStatus::Stopped {
                self.entries[key].status = ServerStatus::Detecting;
                self.detect(key, cx);
            }
            return key;
        }
        self.entries.push(Entry {
            language,
            root: root.to_path_buf(),
            spec: None,
            found: None,
            offer: None,
            status: ServerStatus::Detecting,
            server: None,
            info: None,
            label: None,
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            published: HashMap::new(),
            _detect: None,
            _events: None,
            idle_shutdown: None,
        });
        let key = self.entries.len() - 1;
        self.detect(key, cx);
        key
    }

    fn cancel_idle(&mut self, key: usize) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.idle_shutdown = None;
        }
    }

    /// Start (or reset) the idle shutdown timer when `key` has no active
    /// foreground editors, holds, or running agents.
    fn schedule_idle_if_unused(&mut self, key: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        entry.prune_dead_docs();
        if entry.is_needed(cx) || !entry.is_active() {
            entry.idle_shutdown = None;
            return;
        }
        let timeout = self.idle_timeout;
        entry.idle_shutdown = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(timeout).await;
            let _ = this.update(cx, |store, cx| store.stop_if_idle(key, cx));
        }));
    }

    fn stop_if_idle(&mut self, key: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        entry.idle_shutdown = None;
        entry.prune_dead_docs();
        if !entry.is_needed(cx) && entry.is_active() {
            self.stop(key, ServerStatus::Stopped, cx);
            cx.notify();
        }
    }

    fn refresh_visibility(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for key in 0..self.entries.len() {
            self.entries[key].prune_dead_docs();
            let needed = self.entries[key].is_needed(cx);
            if needed {
                self.cancel_idle(key);
                if self.entries[key].status == ServerStatus::Stopped && self.entries[key].has_live_docs() {
                    self.entries[key].status = ServerStatus::Detecting;
                    self.detect(key, cx);
                    changed = true;
                }
            } else if self.entries[key].is_active() && self.entries[key].idle_shutdown.is_none() {
                self.schedule_idle_if_unused(key, cx);
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Hold `path` open with `text` for a view without an editor, starting
    /// the server it needs.
    #[allow(clippy::too_many_arguments)]
    fn hold(
        &mut self,
        language: &'static Language,
        root: &Path,
        path: &Path,
        uri: lsp::Uri,
        language_id: &'static str,
        text: Rope,
        cx: &mut Context<Self>,
    ) -> usize {
        let key = self.entry_for(language, root, Some(path), cx);
        let entry = &mut self.entries[key];
        let running = entry.running();
        let doc = entry.docs.entry(uri.as_str().to_owned()).or_insert_with(|| Doc {
            path: path.to_path_buf(),
            uri,
            language_id,
            version: 0,
            editors: Vec::new(),
            synced: None,
            held: None,
        });
        match &mut doc.held {
            // The first holder's text stands.
            Some(held) => held.holds += 1,
            None => {
                if doc.editors.is_empty()
                    && let Some((client, _)) = running
                {
                    doc.version += 1;
                    let _ = client.did_open(doc.uri.clone(), doc.language_id, doc.version, text.to_string());
                    doc.synced = Some(text.clone());
                }
                doc.held = Some(Held { text, holds: 1 });
            }
        }
        key
    }

    /// A view let go of a file it held open. `clear_problems`: drop what the
    /// server reported on the file once nothing shows or holds it (an
    /// agent's look leaves them, as rust-analyzer's checks of closed files are).
    fn release(&mut self, key: usize, uri_key: &str, clear_problems: bool, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let running = entry.running();
        let Some(doc) = entry.docs.get_mut(uri_key) else {
            return;
        };
        let Some(held) = doc.held.as_mut() else {
            return;
        };
        held.holds -= 1;
        if held.holds > 0 {
            return;
        }
        doc.held = None;
        if !doc.editors.is_empty() {
            return;
        }
        if let Some((client, _)) = &running
            && doc.synced.is_some()
        {
            let _ = client.did_close(doc.uri.clone());
        }
        self.forget(key, uri_key, running.is_some() && clear_problems, cx);
    }

    /// Nothing shows or holds a file any more. `clear`: its diagnostics go
    /// too.
    fn forget(&mut self, key: usize, uri_key: &str, clear: bool, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let Some(doc) = entry.docs.remove(uri_key) else {
            return;
        };
        if clear {
            entry.diagnostics.remove(uri_key);
            // Cancel any in-flight disk-read publish for this file so it cannot
            // write stale diagnostics back after the file closed.
            *entry.published.entry(uri_key.to_owned()).or_default() += 1;
            // A closed file's diagnostics are no longer kept up to date.
            let (origin, root) = (entry.origin(), entry.root.clone());
            problems::store_for(&root, cx).update(cx, |problems, cx| problems.replace_file(origin, &doc.path, Vec::new(), &root, cx));
        }
        self.schedule_idle_if_unused(key, cx);
    }

    /// Register an editor for `path`, starting the server it needs.
    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        language: &'static Language,
        root: &Path,
        path: &Path,
        uri: lsp::Uri,
        language_id: &'static str,
        editor: DocEditor,
        cx: &mut Context<Self>,
    ) -> usize {
        let key = self.entry_for(language, root, Some(path), cx);
        let uri_key = uri.as_str().to_owned();
        let entry = &mut self.entries[key];
        let running = entry.running();
        let doc = entry.docs.entry(uri_key.clone()).or_insert_with(|| Doc {
            path: path.to_path_buf(),
            uri,
            language_id,
            version: 0,
            editors: Vec::new(),
            synced: None,
            held: None,
        });
        let first = doc.editors.is_empty();
        let editor_entity = editor.editor.upgrade();
        let workspace = editor.workspace.clone();
        doc.editors.push(editor);
        let Some(editor_entity) = editor_entity else {
            return key;
        };
        let provider = DocProvider::for_doc(cx.weak_entity(), key, uri_key, doc);
        match running {
            Some((client, info)) => {
                if first {
                    // A view held the file open with its own text: the editor's
                    // takes over.
                    if doc.synced.take().is_some() {
                        let _ = client.did_close(doc.uri.clone());
                    }
                    let rope = editor_entity.read(cx).text().clone();
                    doc.version += 1;
                    let _ = client.did_open(doc.uri.clone(), doc.language_id, doc.version, rope.to_string());
                    doc.synced = Some(rope);
                }
                install(&editor_entity, provider, Some((info.as_ref(), workspace)), cx);
            }
            // Until the server runs, completion offers words.
            None => install(&editor_entity, provider, None, cx),
        }
        key
    }

    /// Look for the server (and for clangd the compilation database) off
    /// the main thread, then start it.
    fn detect(&mut self, key: usize, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let language = entry.language;
        let root = entry.root.clone();
        let settings = language_settings(&language.id);
        let lookup = cx.background_executor().spawn(async move { look_up(language, &root, &settings) });
        entry._detect = Some(cx.spawn(async move |this, cx| {
            let lookup = lookup.await;
            let _ = this.update(cx, |store, cx| store.start(key, lookup, cx));
        }));
    }

    fn start(&mut self, key: usize, lookup: Lookup, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        entry._detect = None;
        let (found, compile_commands, settings) = match lookup {
            Lookup::Off => {
                (entry.spec, entry.found, entry.offer, entry.status) = (None, None, None, ServerStatus::Disabled);
                cx.notify();
                return;
            }
            Lookup::Missing(offer) => {
                (entry.spec, entry.found, entry.offer, entry.status) = (None, None, offer, ServerStatus::Missing);
                cx.notify();
                return;
            }
            Lookup::Found { found, compile_commands, settings } => (found, compile_commands, settings),
        };
        let Some(spec) = registry().server(&found.server) else {
            return;
        };
        entry.spec = Some(spec);
        entry.offer = None;
        let mut args = found.args.clone();
        if spec.id == "clangd" {
            if !args.iter().any(|arg| arg == "-j" || arg.starts_with("-j=") || arg.starts_with("-j")) {
                let jobs = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4));
                args.push(format!("-j={jobs}"));
            }
            #[cfg(target_os = "linux")]
            if !args.iter().any(|arg| arg == "--malloc-trim") {
                args.push("--malloc-trim".to_owned());
            }
        }
        if let Some(dir) = compile_commands {
            args.push(format!("--compile-commands-dir={}", dir.display()));
        }
        let config = ServerConfig {
            name: spec.id.clone(),
            program: found.program.clone(),
            args,
            root: entry.root.clone(),
            initialization_options: spec.initialization_options.clone(),
            settings,
            backoff: Backoff::default(),
        };
        entry.found = Some(found);
        match LanguageServer::start(config) {
            Ok((server, events)) => {
                entry.server = Some(server);
                entry.status = ServerStatus::Starting;
                entry._events = Some(cx.spawn(async move |this, cx| {
                    while let Ok(event) = events.recv().await {
                        if this.update(cx, |store, cx| store.handle(key, event, cx)).is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(err) => {
                log::warn!("{}: could not start: {err}", spec.id);
                entry.status = ServerStatus::Failed(err.to_string());
            }
        }
        cx.notify();
    }

    /// Look for the servers again and start what is found, after dove's
    /// folder `changed` (an install, an update, a removal) or the settings
    /// of `language` changed: every root of `language`, those whose server
    /// is missing or down, and those run from `changed`.
    pub fn refresh(&mut self, language: Option<&str>, changed: Option<&Path>, cx: &mut Context<Self>) {
        for key in 0..self.entries.len() {
            self.entries[key].prune_dead_docs();
            let entry = &self.entries[key];
            let has_docs = entry.has_live_docs();
            let matches_filter = language.is_some_and(|language| entry.language.id == language)
                || changed.is_some_and(|dir| entry.found.as_ref().is_some_and(|found| runs_from(found, dir)));
            if !has_docs {
                // Never wake up a stopped server that has no open documents; if
                // settings or binaries changed for an idle running server, stop
                // it cleanly so the next opened file detects fresh.
                if matches_filter && entry.is_active() {
                    self.stop(key, ServerStatus::Stopped, cx);
                }
                continue;
            }
            let wanted = matches_filter || matches!(entry.status, ServerStatus::Missing | ServerStatus::Failed(_) | ServerStatus::Stopped);
            if wanted {
                self.stop(key, ServerStatus::Detecting, cx);
                self.detect(key, cx);
            }
        }
        cx.notify();
    }

    /// Stop every server run from `dir` (to replace or remove it there); the
    /// servers, to wait for their processes to end. They are looked for
    /// again on [`LspStore::refresh`].
    pub fn stop_running_from(&mut self, dir: &Path, cx: &mut Context<Self>) -> Vec<LanguageServer> {
        let mut stopped = Vec::new();
        for key in 0..self.entries.len() {
            if self.entries[key].found.as_ref().is_some_and(|found| runs_from(found, dir)) {
                stopped.extend(self.entries[key].server.clone());
                self.stop(key, ServerStatus::Stopped, cx);
            }
        }
        cx.notify();
        stopped
    }

    /// Shut the entry's server down without waiting for its events: it ends
    /// in `status`.
    fn stop(&mut self, key: usize, status: ServerStatus, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        entry._events = None;
        entry._detect = None;
        entry.idle_shutdown = None;
        if let Some(server) = entry.server.take() {
            server.shutdown();
        }
        self.went_down(key, status, cx);
    }

    fn handle(&mut self, key: usize, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Started(info) => {
                let entry = &mut self.entries[key];
                entry.label = Some(status_label(entry.name(), info.version.as_deref()));
                entry.info = Some(info);
                entry.status = ServerStatus::Running;
                self.open_all(key, cx);
                self.schedule_idle_if_unused(key, cx);
            }
            Event::Diagnostics(params) => self.publish(key, params, cx),
            Event::Progress => {}
            Event::ApplyEdit(mut request) => {
                // An agent running a code action's command writes the edits itself.
                if let Some(agent) = self.agent_edits.get(&key) {
                    match agent.try_send(request) {
                        Ok(()) => return,
                        Err(error) => request = error.into_inner(),
                    }
                }
                let result = self.apply_workspace_edit(key, &request.edit, cx);
                if let Err(err) = &result {
                    log::warn!("{}: could not apply an edit: {err}", self.entries[key].name());
                }
                let failure = result.err();
                request.respond(failure.is_none(), failure);
            }
            Event::Crashed { reason, .. } => {
                log::warn!("{}: {reason}", self.entries[key].name());
                self.went_down(key, ServerStatus::Restarting, cx);
            }
            Event::Failed(reason) => self.went_down(key, ServerStatus::Failed(reason), cx),
            Event::Stopped => self.went_down(key, ServerStatus::Stopped, cx),
        }
        cx.notify();
    }

    /// The server is (newly) up: open every document and give their
    /// editors its features.
    fn open_all(&mut self, key: usize, cx: &mut Context<Self>) {
        let store = cx.weak_entity();
        let entry = &mut self.entries[key];
        let Some((client, info)) = entry.running() else {
            return;
        };
        for (uri_key, doc) in &mut entry.docs {
            doc.editors.retain(|editor| editor.editor.upgrade().is_some());
            // An editor's text, else the text a view holds the file with.
            let first = doc.editors.first().and_then(|editor| editor.editor.upgrade());
            let Some(rope) = first.map(|first| first.read(cx).text().clone()).or_else(|| doc.held.as_ref().map(|held| held.text.clone()))
            else {
                continue;
            };
            doc.version += 1;
            let _ = client.did_open(doc.uri.clone(), doc.language_id, doc.version, rope.to_string());
            doc.synced = Some(rope);
            let provider = DocProvider::for_doc(store.clone(), key, uri_key.clone(), doc);
            for editor in &doc.editors {
                if let Some(entity) = editor.editor.upgrade() {
                    install(&entity, provider.clone(), Some((info.as_ref(), editor.workspace.clone())), cx);
                }
            }
        }
    }

    /// The server stopped answering: its problems are stale and its
    /// features gone until it is back.
    fn went_down(&mut self, key: usize, status: ServerStatus, cx: &mut Context<Self>) {
        let store = cx.weak_entity();
        let entry = &mut self.entries[key];
        entry.status = status;
        entry.info = None;
        entry.label = None;
        // Clear the files this server reported on, not every server's.
        let reported: Vec<PathBuf> =
            entry.diagnostics.drain().filter_map(|(uri, _)| uri.parse::<lsp::Uri>().ok().as_ref().and_then(uri_to_path)).collect();
        for (uri_key, doc) in &mut entry.docs {
            doc.synced = None;
            // Completion offers words until the server is back.
            let provider = DocProvider::for_doc(store.clone(), key, uri_key.clone(), doc);
            for editor in &doc.editors {
                if let Some(entity) = editor.editor.upgrade() {
                    install(&entity, provider.clone(), None, cx);
                }
            }
        }
        for count in entry.published.values_mut() {
            *count += 1;
        }
        let (origin, root) = (entry.origin(), entry.root.clone());
        problems::store_for(&root, cx).update(cx, |problems, cx| {
            for path in &reported {
                problems.replace_file(origin, path, Vec::new(), &root, cx);
            }
        });
    }

    /// Forward an editor's edits to the server.
    fn edited(&mut self, key: usize, uri_key: &str, editor: &Entity<EditorState>, edits: &[(InputEdit, Rope)]) {
        let entry = &mut self.entries[key];
        let encoding = entry.encoding();
        let running = entry.running();
        let Some(doc) = entry.docs.get_mut(uri_key) else {
            return;
        };
        if doc.editors.first().map(|first| first.id) != Some(editor.entity_id()) {
            return;
        }
        let Some((client, info)) = running else {
            return;
        };
        let Some((_, latest)) = edits.last() else {
            return;
        };
        let kind = info.sync_kind();
        if kind == lsp::TextDocumentSyncKind::NONE {
            doc.synced = Some(latest.clone());
            return;
        }
        let changes = match doc.synced.take() {
            Some(mut before) if kind == lsp::TextDocumentSyncKind::INCREMENTAL => {
                let mut changes = Vec::with_capacity(edits.len());
                for (edit, after) in edits {
                    let range = lsp::Range::new(
                        lsp_position(&before, edit.start_byte, encoding),
                        lsp_position(&before, edit.old_end_byte, encoding),
                    );
                    let end = edit.new_end_byte.min(after.len()).max(edit.start_byte.min(after.len()));
                    let start = edit.start_byte.min(end);
                    changes.push(lsp::TextDocumentContentChangeEvent {
                        range: Some(range),
                        range_length: None,
                        text: after.slice(start..end).to_string(),
                    });
                    before = after.clone();
                }
                changes
            }
            _ => {
                vec![lsp::TextDocumentContentChangeEvent { range: None, range_length: None, text: latest.to_string() }]
            }
        };
        doc.version += 1;
        let _ = client.did_change(doc.uri.clone(), doc.version, changes);
        doc.synced = Some(latest.clone());
    }

    fn saved(&mut self, key: usize, uri_key: &str, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let Some((client, info)) = entry.running() else {
            return;
        };
        let Some(doc) = entry.docs.get(uri_key) else {
            return;
        };
        let text = if info.save_includes_text() {
            doc.editors.first().and_then(|editor| editor.editor.upgrade()).map(|editor| editor.read(cx).text().to_string())
        } else {
            None
        };
        let _ = client.did_save(doc.uri.clone(), text);
    }

    /// An editor went away.
    fn close(&mut self, key: usize, uri_key: &str, editor_id: EntityId, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let running = entry.running();
        let Some(doc) = entry.docs.get_mut(uri_key) else {
            return;
        };
        let was_first = doc.editors.first().is_some_and(|first| first.id == editor_id);
        doc.editors.retain(|editor| editor.id != editor_id && editor.editor.upgrade().is_some());
        let next = doc.editors.first().and_then(|editor| editor.editor.upgrade());
        if let Some((client, _)) = &running
            && was_first
        {
            // The server has the closed editor's text: give it the next
            // one's, or the text a view holds the file with.
            let _ = client.did_close(doc.uri.clone());
            doc.synced = None;
            let rope = match &next {
                Some(next) => Some(next.read(cx).text().clone()),
                None => doc.held.as_ref().map(|held| held.text.clone()),
            };
            if let Some(rope) = rope {
                doc.version += 1;
                let _ = client.did_open(doc.uri.clone(), doc.language_id, doc.version, rope.to_string());
                doc.synced = Some(rope);
            }
        }
        if next.is_none() && doc.held.is_none() {
            self.forget(key, uri_key, running.is_some(), cx);
        }
    }

    /// Put what the server says about one file in the problems store.
    fn publish(&mut self, key: usize, params: lsp::PublishDiagnosticsParams, cx: &mut Context<Self>) {
        let entry = &mut self.entries[key];
        let Some(path) = uri_to_path(&params.uri) else {
            return;
        };
        let uri_key = params.uri.as_str().to_owned();
        let encoding = entry.encoding();
        let server = entry.name();
        let origin = entry.origin();
        let root = entry.root.clone();
        let generation = {
            let counter = entry.published.entry(uri_key.clone()).or_default();
            *counter += 1;
            *counter
        };
        let open = entry.docs.get(&uri_key).and_then(|doc| doc.editors.first()).and_then(|editor| editor.editor.upgrade());
        let diagnostics = params.diagnostics;
        if diagnostics.is_empty() {
            entry.diagnostics.remove(&uri_key);
            problems::store_for(&root, cx).update(cx, |problems, cx| problems.replace_file(origin, &path, Vec::new(), &root, cx));
            return;
        }
        match open {
            Some(editor) => {
                let rope = editor.read(cx).text().clone();
                let converted = to_problems(&path, &diagnostics, &|row| rope.slice_line(row as usize).to_string(), encoding, server);
                entry.diagnostics.insert(uri_key, diagnostics);
                problems::store_for(&root, cx).update(cx, |problems, cx| problems.replace_file(origin, &path, converted, &root, cx));
            }
            None => {
                // A file no editor shows (rust-analyzer checks the whole
                // crate): its columns come from the file on disk.
                entry.diagnostics.insert(uri_key.clone(), diagnostics.clone());
                let work = cx.background_executor().spawn({
                    let path = path.clone();
                    async move {
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        let lines: Vec<&str> = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
                        to_problems(
                            &path,
                            &diagnostics,
                            &|row| lines.get(row as usize).copied().unwrap_or_default().to_owned(),
                            encoding,
                            server,
                        )
                    }
                });
                cx.spawn(async move |this, cx| {
                    let converted = work.await;
                    let _ = this.update(cx, |store, cx| {
                        let current = store.entries[key].published.get(&uri_key).copied();
                        if current == Some(generation) {
                            problems::store_for(&root, cx)
                                .update(cx, |problems, cx| problems.replace_file(origin, &path, converted, &root, cx));
                        }
                    });
                })
                .detach();
            }
        }
    }

    /// The server's diagnostics in `uri_key` that touch `range`.
    fn diagnostics_in(&self, key: usize, uri_key: &str, range: lsp::Range) -> Vec<lsp::Diagnostic> {
        self.entries[key]
            .diagnostics
            .get(uri_key)
            .map(|diagnostics| {
                diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.range.start <= range.end && range.start <= diagnostic.range.end)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The editor showing `path`, if any, and its window.
    fn open_editor(&self, path: &Path) -> Option<(Entity<EditorState>, AnyWindowHandle)> {
        self.entries
            .iter()
            .flat_map(|entry| entry.docs.values())
            .filter(|doc| same_path(&doc.path, path))
            .flat_map(|doc| doc.editors.first())
            .find_map(|editor| editor.editor.upgrade().map(|entity| (entity, editor.window)))
    }

    /// Apply a server's workspace edit: in the editor for open files, on
    /// disk for the rest.
    fn apply_workspace_edit(&mut self, key: usize, edit: &lsp::WorkspaceEdit, cx: &mut Context<Self>) -> Result<(), String> {
        let encoding = self.entries[key].encoding();
        if let Some(changes) = &edit.document_changes {
            match changes {
                lsp::DocumentChanges::Edits(edits) => {
                    for edit in edits {
                        self.apply_text_edits(&edit.text_document.uri, &text_edits(&edit.edits), encoding, cx)?;
                    }
                }
                lsp::DocumentChanges::Operations(operations) => {
                    for operation in operations {
                        match operation {
                            lsp::DocumentChangeOperation::Edit(edit) => {
                                self.apply_text_edits(&edit.text_document.uri, &text_edits(&edit.edits), encoding, cx)?
                            }
                            lsp::DocumentChangeOperation::Op(operation) => apply_resource_op(operation)?,
                        }
                    }
                }
            }
        } else if let Some(changes) = &edit.changes {
            for (uri, edits) in changes {
                self.apply_text_edits(uri, edits, encoding, cx)?;
            }
        }
        Ok(())
    }

    fn apply_text_edits(
        &mut self,
        uri: &lsp::Uri,
        edits: &[lsp::TextEdit],
        encoding: PositionEncoding,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if edits.is_empty() {
            return Ok(());
        }
        let path = uri_to_path(uri).ok_or_else(|| format!("{} is not a file", uri.as_str()))?;
        if let Some((editor, window)) = self.open_editor(&path) {
            let rope = editor.read(cx).text().clone();
            let text = rope.to_string();
            let edits = edits::byte_edits(&rope, edits, encoding);
            // One replacement, so the edits undo together.
            let Some((range, new_text)) = edits::merged(&text, &edits) else {
                return Ok(());
            };
            let caret = edits::moved(&text, editor.read(cx).cursor(), &edits);
            let merged = vec![lsp::TextEdit::new(
                lsp::Range::new(rope.offset_to_position(range.start), rope.offset_to_position(range.end)),
                new_text,
            )];
            cx.update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.apply_lsp_edits(&merged, window, cx);
                    editor.set_selected_range(caret..caret, cx);
                });
            })
            .map_err(|err| err.to_string())
        } else {
            let text = std::fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            let edited = apply_to_text(&text, edits, encoding);
            std::fs::write(&path, edited).map_err(|err| format!("{}: {err}", path.display()))
        }
    }

    /// Shut down every active language server and mark its entry `Stopped` so
    /// reopening a file later detects and starts it again without invalidating
    /// existing entry indices.
    fn stop_all(&mut self, cx: &mut Context<Self>) {
        let mut stopped_any = false;
        for key in 0..self.entries.len() {
            if self.entries[key].is_active() {
                self.stop(key, ServerStatus::Stopped, cx);
                stopped_any = true;
            }
        }
        if stopped_any {
            cx.notify();
        }
    }

    /// Shut down every active language server rooted inside `root` that no
    /// longer has any live open editors or holds.
    fn stop_project(&mut self, root: &Path, cx: &mut Context<Self>) {
        let mut stopped_any = false;
        for key in 0..self.entries.len() {
            let within = same_path(&self.entries[key].root, root) || dove_os::paths::within(root, &self.entries[key].root);
            if !within {
                continue;
            }
            self.entries[key].prune_dead_docs();
            if !self.entries[key].has_live_docs() && self.entries[key].is_active() {
                self.stop(key, ServerStatus::Stopped, cx);
                stopped_any = true;
            }
        }
        if stopped_any {
            cx.notify();
        }
    }

    fn shutdown_all(&mut self) {
        for entry in &mut self.entries {
            if let Some(server) = entry.server.take() {
                server.shutdown();
            }
        }
    }

    /// The texts of the documents open in editors in `language_id`, but for
    /// `path`'s, for word completion.
    fn open_texts(&self, language_id: &str, path: &Path, cx: &App) -> Vec<Rope> {
        let served = self
            .entries
            .iter()
            .flat_map(|entry| entry.docs.values())
            .filter(|doc| doc.language_id == language_id && !same_path(&doc.path, path))
            .filter_map(|doc| doc.editors.iter().find_map(|editor| editor.editor.upgrade()));
        let plain = self
            .plain
            .values()
            .filter(|doc| doc.language_id == language_id && !same_path(&doc.path, path))
            .filter_map(|doc| doc.editor.upgrade());
        served.chain(plain).map(|editor| editor.read(cx).text().clone()).collect()
    }
}

/// Give `editor` the server's features, or with no server running only
/// completion (of words) through `provider`.
fn install(editor: &Entity<EditorState>, provider: Rc<DocProvider>, server: Option<(&ServerInfo, WeakEntity<Workspace>)>, cx: &mut App) {
    let Some((info, workspace)) = server else {
        install_completion_only(editor, provider, cx);
        return;
    };
    editor.update(cx, |editor, cx| {
        let features = editor.lsp_mut();
        features.hover_provider = info.has_hover().then(|| provider.clone() as Rc<dyn HoverProvider>);
        features.definition_provider = info.has_definition().then(|| provider.clone() as Rc<dyn DefinitionProvider>);
        // Without the server's completion, the provider offers words.
        features.completion_provider = Some(provider.clone() as Rc<dyn CompletionProvider>);
        features.code_action_providers =
            if info.has_code_actions() { vec![provider.clone() as Rc<dyn CodeActionProvider>] } else { Vec::new() };
        let own = provider.path.clone();
        let show_document: ShowDocumentHandler = Rc::new(move |params, window, cx| {
            // Within the file the editor moves by itself.
            let Some(path) = uri_to_path(&params.uri).filter(|path| !same_path(path, &own)) else {
                return false;
            };
            let start = params.selection.map(|range| range.start).unwrap_or_default();
            let workspace = workspace.clone();
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, start.line + 1, start.character + 1, window, cx));
            });
            true
        });
        features.show_document = Some(show_document);
        cx.notify();
    });
}

/// Take a server's features from `editor`, leaving only `completion`.
fn install_completion_only(editor: &Entity<EditorState>, completion: Rc<dyn CompletionProvider>, cx: &mut App) {
    editor.update(cx, |editor, cx| {
        let features = editor.lsp_mut();
        features.hover_provider = None;
        features.definition_provider = None;
        features.completion_provider = Some(completion);
        features.code_action_providers = Vec::new();
        features.show_document = None;
        cx.notify();
    });
}

/// The texts of the other documents open in `language_id`, for word
/// completion in `path`.
fn other_texts(store: &WeakEntity<LspStore>, language_id: &str, path: &Path, cx: &App) -> Vec<Rope> {
    store.upgrade().map(|store| store.read(cx).open_texts(language_id, path, cx)).unwrap_or_default()
}

/// Whether typing `new_text` may start a word to complete.
fn ends_in_word(new_text: &str) -> bool {
    new_text.chars().last().is_some_and(|last| last.is_alphanumeric() || last == '_')
}

/// Settings › Editor › Complete as I type: off, the list opens only when
/// asked for (Ctrl Space).
fn completes_as_you_type() -> bool {
    crate::settings::store::get("editor.complete_as_you_type", None)
}

/// Completion for a file no server covers: the open documents' words.
struct WordsProvider {
    store: WeakEntity<LspStore>,
    path: PathBuf,
    language_id: &'static str,
}

impl CompletionProvider for WordsProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: lsp::CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<lsp::CompletionResponse>> {
        let others = other_texts(&self.store, self.language_id, &self.path, cx);
        let rope = text.clone();
        cx.background_executor()
            .spawn(async move { Ok(lsp::CompletionResponse::Array(words::items(words::collect(&rope, offset, &others)))) })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        completes_as_you_type() && ends_in_word(new_text)
    }

    fn inline_completion(
        &self,
        text: &Rope,
        offset: usize,
        _: lsp::InlineCompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<lsp::InlineCompletionResponse>> {
        suggest::suggest(text, offset, self.language_id, &self.path, cx)
    }

    fn inline_completion_debounce(&self) -> std::time::Duration {
        suggest::debounce()
    }
}

/// The editor's view of one document's server.
struct DocProvider {
    store: WeakEntity<LspStore>,
    key: usize,
    uri: lsp::Uri,
    uri_key: String,
    path: PathBuf,
    /// For word completion from the documents in the same language.
    language_id: &'static str,
}

impl DocProvider {
    fn for_doc(store: WeakEntity<LspStore>, key: usize, uri_key: String, doc: &Doc) -> Rc<Self> {
        Rc::new(DocProvider { store, key, uri: doc.uri.clone(), uri_key, path: doc.path.clone(), language_id: doc.language_id })
    }

    fn running(&self, cx: &App) -> Option<(Client, Arc<ServerInfo>)> {
        self.store.upgrade()?.read(cx).entries.get(self.key)?.running()
    }

    /// The text the server has for the document.
    fn synced(&self, cx: &App) -> Option<Rope> {
        let store = self.store.upgrade()?;
        store.read(cx).entries.get(self.key)?.docs.get(&self.uri_key)?.synced.clone()
    }

    fn code_actions_for(&self, rope: &Rope, range: Range<usize>, cx: &mut App) -> Task<Result<Vec<lsp::CodeAction>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        if !info.has_code_actions() {
            return Task::ready(Ok(Vec::new()));
        }
        let encoding = info.encoding;
        let range = lsp::Range::new(lsp_position(rope, range.start, encoding), lsp_position(rope, range.end, encoding));
        let diagnostics =
            self.store.upgrade().map(|store| store.read(cx).diagnostics_in(self.key, &self.uri_key, range)).unwrap_or_default();
        let request = client.code_actions(self.uri.clone(), range, diagnostics, None);
        cx.background_executor().spawn(async move {
            let mut actions: Vec<lsp::CodeAction> = request
                .await?
                .unwrap_or_default()
                .into_iter()
                .filter_map(|item| match item {
                    lsp::CodeActionOrCommand::Command(command) => {
                        Some(lsp::CodeAction { title: command.title.clone(), command: Some(command), ..Default::default() })
                    }
                    lsp::CodeActionOrCommand::CodeAction(action) => action.disabled.is_none().then_some(action),
                })
                .collect();
            // Preferred fixes, then other fixes, then the rest.
            actions.sort_by_key(|action| {
                let fix = action.kind.as_ref().is_some_and(|kind| kind.as_str().starts_with(lsp::CodeActionKind::QUICKFIX.as_str()));
                (action.is_preferred != Some(true), !fix)
            });
            Ok(actions)
        })
    }

    fn references_at(&self, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Vec<Reference>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        if !info.has_references() {
            return Task::ready(Ok(Vec::new()));
        }
        let encoding = info.encoding;
        let request = client.references(self.uri.clone(), lsp_position(rope, offset, encoding));
        let rope = rope.clone();
        let own = self.path.clone();
        cx.background_executor().spawn(async move { Ok(references_from(request.await?.unwrap_or_default(), &rope, &own, encoding)) })
    }

    fn goto(&self, goto: Goto, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Vec<Reference>>> {
        let Some((client, info)) = self.running(cx).filter(|(_, info)| goto.supported(info)) else {
            return Task::ready(Ok(Vec::new()));
        };
        let encoding = info.encoding;
        let position = lsp_position(rope, offset, encoding);
        let request: std::pin::Pin<Box<dyn Future<Output = dove_lsp::Result<Option<lsp::GotoDefinitionResponse>>> + Send>> = match goto {
            Goto::TypeDefinition => Box::pin(client.type_definition(self.uri.clone(), position)),
            Goto::Implementation => Box::pin(client.implementation(self.uri.clone(), position)),
        };
        let rope = rope.clone();
        let own = self.path.clone();
        cx.background_executor().spawn(async move {
            let at = |link: lsp::LocationLink| lsp::Location::new(link.target_uri, link.target_selection_range);
            let locations = match request.await? {
                None => Vec::new(),
                Some(lsp::GotoDefinitionResponse::Scalar(location)) => vec![location],
                Some(lsp::GotoDefinitionResponse::Array(locations)) => locations,
                Some(lsp::GotoDefinitionResponse::Link(links)) => links.into_iter().map(at).collect(),
            };
            Ok(references_from(locations, &rope, &own, encoding))
        })
    }

    fn prepare_rename(&self, rope: &Rope, offset: usize, cx: &mut App) -> Task<Result<Option<RenameTarget>>> {
        let Some((client, info)) = self.running(cx).filter(|(_, info)| info.has_rename()) else {
            return Task::ready(Ok(None));
        };
        let encoding = info.encoding;
        if !info.prepares_rename() {
            return Task::ready(Ok(edits::rename_target(rope, offset, encoding, None)));
        }
        let request = client.prepare_rename(self.uri.clone(), lsp_position(rope, offset, encoding));
        let rope = rope.clone();
        cx.background_executor().spawn(async move { Ok(edits::rename_target(&rope, offset, encoding, Some(request.await?))) })
    }

    fn rename(&self, rope: &Rope, target: &RenameTarget, new_name: String, cx: &mut App) -> Task<Result<usize>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Err(anyhow!("the language server is not running")));
        };
        let position = edits::rename_position(rope, target, info.encoding);
        let request = client.rename(self.uri.clone(), position, new_name);
        let store = self.store.clone();
        let key = self.key;
        cx.spawn(async move |cx| {
            let Some(edit) = request.await? else {
                return Ok(0);
            };
            store.update(cx, |store, cx| store.apply_workspace_edit(key, &edit, cx))?.map_err(anyhow::Error::msg)?;
            Ok(edits::files_in(&edit))
        })
    }

    fn symbols(&self, cx: &mut App) -> Task<Result<Vec<Symbol>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Err(anyhow!("the language server is not running")));
        };
        // The server's positions are read in the text it has.
        let Some(rope) = self.synced(cx) else {
            return Task::ready(Err(anyhow!("the language server has not opened the file yet")));
        };
        let request = client.document_symbols(self.uri.clone());
        let path = self.path.clone();
        cx.background_executor().spawn(async move { Ok(symbols::of_document(request.await?, &path, &rope, info.encoding)) })
    }

    fn outline(&self, cx: &mut App) -> Task<Result<Vec<OutlineSymbol>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Err(anyhow!("the language server is not running")));
        };
        let Some(rope) = self.synced(cx) else {
            return Task::ready(Err(anyhow!("the language server has not opened the file yet")));
        };
        let request = client.document_symbols(self.uri.clone());
        cx.background_executor().spawn(async move { Ok(outline::of_response(request.await?, &rope, info.encoding)) })
    }

    /// Ask the server to format the whole file, or the bytes `range` of it,
    /// and apply its edits if the file has not changed meanwhile.
    fn formatting(&self, range: Option<std::ops::Range<usize>>, indent: Indent, cx: &mut App) -> Task<Result<bool>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Err(anyhow!("the language server is not running")));
        };
        let Some(rope) = self.synced(cx) else {
            return Task::ready(Err(anyhow!("the language server has not opened the file yet")));
        };
        let options = formatting_options(indent);
        type Edits = std::result::Result<Option<Vec<lsp::TextEdit>>, dove_lsp::Error>;
        // A server without range formatting formats the whole file: its
        // edits are made only when they change nothing outside the range's
        // lines (an edit may span them: dropping it could lose a line).
        let mut keep_lines = None;
        let request: std::pin::Pin<Box<dyn Future<Output = Edits>>> = match range {
            None => Box::pin(client.formatting(self.uri.clone(), options)),
            Some(range) => {
                let range = lsp::Range {
                    start: lsp_position(&rope, range.start, info.encoding),
                    end: lsp_position(&rope, range.end, info.encoding),
                };
                if info.has_range_formatting() {
                    Box::pin(client.range_formatting(self.uri.clone(), range, options))
                } else {
                    // A selection ending at a line's start leaves that line out.
                    let end = range.end;
                    let last = if end.character == 0 && end.line > range.start.line { end.line - 1 } else { end.line };
                    keep_lines = Some(range.start.line..=last);
                    Box::pin(client.formatting(self.uri.clone(), options))
                }
            }
        };
        let store = self.store.clone();
        let key = self.key;
        let uri = self.uri.clone();
        let uri_key = self.uri_key.clone();
        cx.spawn(async move |cx| {
            let edits = request.await?.unwrap_or_default();
            if let Some(lines) = keep_lines
                && !changes_only(&rope, &edits, lines, info.encoding)
            {
                return Err(anyhow!(
                    "this language server formats only whole files, and formatting this one changes lines outside the selection: use Format Document"
                ));
            }
            if edits.is_empty() {
                return Ok(false);
            }
            store
                .update(cx, |store, cx| {
                    // The edits are for the text they were asked about.
                    let synced = store.entries.get(key).and_then(|entry| entry.docs.get(&uri_key)?.synced.as_ref());
                    if synced != Some(&rope) {
                        return Err("the file changed while it was being formatted".to_owned());
                    }
                    store.apply_text_edits(&uri, &edits, info.encoding, cx)
                })?
                .map_err(anyhow::Error::msg)?;
            Ok(true)
        })
    }

    fn signature_help(
        &self,
        rope: &Rope,
        offset: usize,
        trigger: Option<char>,
        retrigger: bool,
        cx: &mut App,
    ) -> Task<Result<Option<Signature>>> {
        let Some((client, info)) = self.running(cx).filter(|(_, info)| info.has_signature_help()) else {
            return Task::ready(Ok(None));
        };
        let context = lsp::SignatureHelpContext {
            trigger_kind: match trigger {
                Some(_) => lsp::SignatureHelpTriggerKind::TRIGGER_CHARACTER,
                None => lsp::SignatureHelpTriggerKind::CONTENT_CHANGE,
            },
            trigger_character: trigger.map(String::from),
            is_retrigger: retrigger,
            active_signature_help: None,
        };
        let request = client.signature_help(self.uri.clone(), lsp_position(rope, offset, info.encoding), Some(context));
        cx.background_executor().spawn(async move { Ok(request.await?.as_ref().and_then(signature::shown)) })
    }

    fn perform(&self, action: lsp::CodeAction, cx: &mut App) -> Task<Result<()>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Err(anyhow!("the language server is not running")));
        };
        let store = self.store.clone();
        let key = self.key;
        let resolve = (action.edit.is_none() && info.resolves_code_actions()).then(|| client.resolve_code_action(action.clone()));
        cx.spawn(async move |cx| {
            let action = match resolve {
                Some(resolve) => resolve.await?,
                None => action,
            };
            if let Some(edit) = &action.edit {
                store.update(cx, |store, cx| store.apply_workspace_edit(key, edit, cx))?.map_err(anyhow::Error::msg)?;
            }
            if let Some(command) = action.command {
                client.execute_command(command.command, command.arguments.unwrap_or_default()).await?;
            }
            Ok(())
        })
    }
}

/// The options a formatting request sends: the file's indent, so a server
/// without its own config (`.clang-format`, `.editorconfig`, prettier's)
/// keeps the indent the file has.
fn formatting_options(indent: Indent) -> lsp::FormattingOptions {
    lsp::FormattingOptions { tab_size: indent.size as u32, insert_spaces: !indent.tabs, ..Default::default() }
}

impl HoverProvider for DocProvider {
    fn hover(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Option<lsp::Hover>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Ok(None));
        };
        let encoding = info.encoding;
        let request = client.hover(self.uri.clone(), lsp_position(text, offset, encoding));
        let rope = text.clone();
        cx.background_executor().spawn(async move {
            let Some(mut hover) = request.await? else {
                return Ok(None);
            };
            hover.range = hover.range.map(|range| editor_range(&rope, range, encoding));
            Ok(Some(hover))
        })
    }
}

impl DefinitionProvider for DocProvider {
    fn definitions(&self, text: &Rope, offset: usize, _: &mut Window, cx: &mut App) -> Task<Result<Vec<lsp::LocationLink>>> {
        let Some((client, info)) = self.running(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        let encoding = info.encoding;
        let request = client.definition(self.uri.clone(), lsp_position(text, offset, encoding));
        let rope = text.clone();
        let own = self.path.clone();
        cx.background_executor().spawn(async move {
            let links = match request.await? {
                None => Vec::new(),
                Some(lsp::GotoDefinitionResponse::Scalar(location)) => vec![link(location)],
                Some(lsp::GotoDefinitionResponse::Array(locations)) => locations.into_iter().map(link).collect(),
                Some(lsp::GotoDefinitionResponse::Link(links)) => links,
            };
            // Other files are read to turn their columns into characters.
            let mut files: HashMap<PathBuf, String> = HashMap::new();
            Ok(links
                .into_iter()
                .map(|mut link| {
                    link.origin_selection_range = link.origin_selection_range.map(|range| editor_range(&rope, range, encoding));
                    match uri_to_path(&link.target_uri) {
                        Some(path) if same_path(&path, &own) => {
                            link.target_range = editor_range(&rope, link.target_range, encoding);
                            link.target_selection_range = editor_range(&rope, link.target_selection_range, encoding);
                        }
                        Some(path) => {
                            let text = files.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).unwrap_or_default());
                            let lines: Vec<&str> = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
                            let convert = |range: lsp::Range| text_range(&lines, range, encoding);
                            link.target_range = convert(link.target_range);
                            link.target_selection_range = convert(link.target_selection_range);
                        }
                        None => {}
                    }
                    link
                })
                .collect())
        })
    }
}

impl CompletionProvider for DocProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: lsp::CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<lsp::CompletionResponse>> {
        // When the server has nothing (or there is none), the open
        // documents' words.
        let others = other_texts(&self.store, self.language_id, &self.path, cx);
        let rope = text.clone();
        let Some((client, info)) = self.running(cx).filter(|(_, info)| info.has_completion()) else {
            return cx
                .background_executor()
                .spawn(async move { Ok(lsp::CompletionResponse::Array(words::items(words::collect(&rope, offset, &others)))) });
        };
        let encoding = info.encoding;
        let request = client.completion(self.uri.clone(), lsp_position(text, offset, encoding), Some(trigger));
        let name = info.name.clone();
        // As vscode-languageclient: the server's `allCommitCharacters` for
        // items that name none.
        let commit_characters = info.completion_commit_characters().map(<[String]>::to_vec);
        cx.background_executor().spawn(async move {
            let mut response = match request.await {
                Ok(response) => response.unwrap_or(lsp::CompletionResponse::Array(Vec::new())),
                Err(err) => {
                    log::debug!("{name}: completion: {err}");
                    lsp::CompletionResponse::Array(Vec::new())
                }
            };
            let items = match &mut response {
                lsp::CompletionResponse::Array(items) => items,
                lsp::CompletionResponse::List(list) => &mut list.items,
            };
            if items.is_empty() {
                *items = words::items(words::collect(&rope, offset, &others));
            } else {
                for item in items.iter_mut() {
                    convert_completion_edits(item, &rope, encoding);
                    shape_call_completion(item);
                    if item.commit_characters.is_none() {
                        item.commit_characters.clone_from(&commit_characters);
                    }
                }
            }
            Ok(response)
        })
    }

    fn inline_completion(
        &self,
        text: &Rope,
        offset: usize,
        _: lsp::InlineCompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<lsp::InlineCompletionResponse>> {
        suggest::suggest(text, offset, self.language_id, &self.path, cx)
    }

    fn inline_completion_debounce(&self) -> std::time::Duration {
        suggest::debounce()
    }

    fn resolve_completion(&self, item: lsp::CompletionItem, cx: &mut App) -> Task<Result<lsp::CompletionItem>> {
        let Some((client, info)) = self.running(cx).filter(|(_, info)| info.resolves_completions()) else {
            return Task::ready(Ok(item));
        };
        // The server's positions are read in the text it has.
        let Some(rope) = self.synced(cx) else {
            return Task::ready(Ok(item));
        };
        let encoding = info.encoding;
        // The item's edits are in the editor's characters by now: the
        // server gets it without them, and they stay unless it sends new ones.
        let request = client.completion_resolve(lsp::CompletionItem { text_edit: None, additional_text_edits: None, ..item.clone() });
        let name = info.name.clone();
        cx.background_executor().spawn(async move {
            let mut resolved = match request.await {
                Ok(resolved) => resolved,
                Err(err) => {
                    log::debug!("{name}: completionItem/resolve: {err}");
                    return Ok(item);
                }
            };
            convert_completion_edits(&mut resolved, &rope, encoding);
            Ok(merge_resolved(item, resolved))
        })
    }

    fn completion_accepted(&self, item: &lsp::CompletionItem, window: &mut Window, cx: &mut App) {
        let Some(command) = item.command.clone() else {
            return;
        };
        match command.command.as_str() {
            // VS Code's own commands, which servers send expecting VS Code:
            // opening the suggestions again is dove's to do too.
            "editor.action.triggerSuggest" => {
                window.defer(cx, |window, cx| window.dispatch_action(Box::new(ShowCompletions), cx));
            }
            name if name.starts_with("editor.") => {}
            _ => {
                let Some((client, info)) = self.running(cx) else {
                    return;
                };
                // As a code action's command: the server's edits come back
                // as workspace/applyEdit.
                let request = client.execute_command(command.command, command.arguments.unwrap_or_default());
                let name = info.name.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = request.await {
                            log::warn!("{name}: a completion's command failed: {err}");
                        }
                    })
                    .detach();
            }
        }
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, cx: &mut App) -> bool {
        let Some(last) = new_text.chars().last().filter(|_| completes_as_you_type()) else {
            return false;
        };
        if ends_in_word(new_text) {
            return true;
        }
        self.running(cx).is_some_and(|(_, info)| info.completion_triggers().iter().any(|trigger| trigger.ends_with(last)))
    }
}

/// A function's completion as 14378 lists it: the name alone, then its
/// arguments by name and what it returns, "(window, f) → Task<R>". The
/// names come from the call snippet the server fills in; without one, the
/// argument types stand in.
fn shape_call_completion(item: &mut lsp::CompletionItem) {
    if !matches!(item.kind, Some(lsp::CompletionItemKind::FUNCTION | lsp::CompletionItemKind::METHOD)) {
        return;
    }
    let Some(description) = item.label_details.as_ref().and_then(|details| details.description.clone()).or_else(|| item.detail.clone())
    else {
        return;
    };
    let snippet = match &item.text_edit {
        Some(lsp::CompletionTextEdit::Edit(edit)) => Some(edit.new_text.as_str()),
        Some(lsp::CompletionTextEdit::InsertAndReplace(edit)) => Some(edit.new_text.as_str()),
        None => item.insert_text.as_deref(),
    };
    let inserts_itself = snippet.is_some();
    let Some(summary) = call_summary(&description, snippet.filter(|_| item.insert_text_format == Some(lsp::InsertTextFormat::SNIPPET)))
    else {
        return;
    };
    let details = item.label_details.get_or_insert_with(Default::default);
    details.detail = None;
    details.description = Some(summary);
    // "spawn(…)" is the name; what goes in is the edit's own text.
    if inserts_itself && let Some(name) = item.label.strip_suffix("(…)").or_else(|| item.label.strip_suffix("()")) {
        item.label = name.to_owned();
    }
}

/// "fn(&mut self, F) -> Task<R>" with the snippet "spawn(${1:f})$0" said
/// as "(f) → Task<R>"; `None` when `description` is no function's.
fn call_summary(description: &str, snippet: Option<&str>) -> Option<String> {
    let after_fn = &description[description.find("fn")? + 2..];
    let open = after_fn.find('(')?;
    let mut depth = 0usize;
    let close = after_fn[open..].char_indices().find_map(|(ix, c)| {
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        (c == ')' && depth == 0).then_some(open + ix)
    })?;
    // The arguments at the top level, without the receiver.
    let inside = &after_fn[open + 1..close];
    let mut types = Vec::new();
    let mut start = 0;
    depth = 0;
    for (ix, c) in inside.char_indices() {
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                types.push(inside[start..ix].trim());
                start = ix + 1;
            }
            _ => {}
        }
    }
    types.push(inside[start..].trim());
    types.retain(|ty| !ty.is_empty() && !ty.ends_with("self"));
    let names = snippet.map(placeholders).unwrap_or_default();
    let arguments = if names.len() == types.len() { names.join(", ") } else { types.join(", ") };
    let returns = after_fn[close + 1..].trim().trim_start_matches("->").trim();
    Some(if returns.is_empty() || returns == "()" { format!("({arguments})") } else { format!("({arguments}) → {returns}") })
}

/// The named placeholders of a snippet, in order: "f(${1:window}, ${2:f})"
/// gives window and f.
fn placeholders(snippet: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = snippet;
    while let Some(at) = rest.find("${") {
        rest = &rest[at + 2..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let Some(named) = rest[digits..].strip_prefix(':') else { continue };
        let Some(end) = named.find('}') else { break };
        names.push(&named[..end]);
        rest = &named[end..];
    }
    names
}

/// Turn a completion item's edits from the server's positions in `rope`
/// into the editor's characters.
fn convert_completion_edits(item: &mut lsp::CompletionItem, rope: &Rope, encoding: PositionEncoding) {
    match &mut item.text_edit {
        Some(lsp::CompletionTextEdit::Edit(edit)) => edit.range = editor_range(rope, edit.range, encoding),
        Some(lsp::CompletionTextEdit::InsertAndReplace(edit)) => {
            edit.insert = editor_range(rope, edit.insert, encoding);
            edit.replace = editor_range(rope, edit.replace, encoding);
        }
        None => {}
    }
    for edit in item.additional_text_edits.iter_mut().flatten() {
        edit.range = editor_range(rope, edit.range, encoding);
    }
}

/// `item` with what `completionItem/resolve` filled in. What the editor
/// filters and ranks by (label, kind, sort and filter text) stays.
fn merge_resolved(mut item: lsp::CompletionItem, resolved: lsp::CompletionItem) -> lsp::CompletionItem {
    let lsp::CompletionItem {
        label_details,
        detail,
        documentation,
        insert_text,
        insert_text_format,
        insert_text_mode,
        text_edit,
        additional_text_edits,
        command,
        commit_characters,
        ..
    } = resolved;
    item.label_details = label_details.or(item.label_details);
    item.detail = detail.or(item.detail);
    item.documentation = documentation.or(item.documentation);
    item.insert_text = insert_text.or(item.insert_text);
    item.insert_text_format = insert_text_format.or(item.insert_text_format);
    item.insert_text_mode = insert_text_mode.or(item.insert_text_mode);
    item.text_edit = text_edit.or(item.text_edit);
    item.additional_text_edits = additional_text_edits.or(item.additional_text_edits);
    item.command = command.or(item.command);
    item.commit_characters = commit_characters.or(item.commit_characters);
    item
}

impl CodeActionProvider for DocProvider {
    fn id(&self) -> SharedString {
        SharedString::new_static("lsp")
    }

    fn code_actions(
        &self,
        state: Entity<EditorState>,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<lsp::CodeAction>>> {
        let rope = state.read(cx).text().clone();
        self.code_actions_for(&rope, range, cx)
    }

    fn perform_code_action(
        &self,
        _: Entity<EditorState>,
        action: lsp::CodeAction,
        _: bool,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        self.perform(action, cx)
    }
}

fn link(location: lsp::Location) -> lsp::LocationLink {
    lsp::LocationLink {
        origin_selection_range: None,
        target_uri: location.uri,
        target_range: location.range,
        target_selection_range: location.range,
    }
}

fn text_edits(edits: &[lsp::OneOf<lsp::TextEdit, lsp::AnnotatedTextEdit>]) -> Vec<lsp::TextEdit> {
    edits
        .iter()
        .map(|edit| match edit {
            lsp::OneOf::Left(edit) => edit.clone(),
            lsp::OneOf::Right(annotated) => annotated.text_edit.clone(),
        })
        .collect()
}

fn apply_resource_op(operation: &lsp::ResourceOp) -> Result<(), String> {
    let path_of = |uri: &lsp::Uri| uri_to_path(uri).ok_or_else(|| format!("{} is not a file", uri.as_str()));
    let result = match operation {
        lsp::ResourceOp::Create(create) => {
            let path = path_of(&create.uri)?;
            let overwrite = create.options.as_ref().and_then(|options| options.overwrite) == Some(true);
            if path.exists() && !overwrite {
                Ok(())
            } else {
                path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, ""))
            }
        }
        lsp::ResourceOp::Rename(rename) => std::fs::rename(path_of(&rename.old_uri)?, path_of(&rename.new_uri)?),
        lsp::ResourceOp::Delete(delete) => {
            let path = path_of(&delete.uri)?;
            if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) }
        }
    };
    result.map_err(|err| err.to_string())
}

// Positions.

fn line_text(rope: &Rope, row: usize) -> String {
    rope.slice_line(row).to_string()
}

/// The server's position of byte `offset` in `rope`.
fn lsp_position(rope: &Rope, offset: usize, encoding: PositionEncoding) -> lsp::Position {
    let point = rope.offset_to_point(offset.min(rope.len()));
    let line = line_text(rope, point.row);
    lsp::Position::new(point.row as u32, encoding.column_of_byte(&line, point.column))
}

/// The byte offset in `rope` of a server's `position`.
fn byte_offset(rope: &Rope, position: lsp::Position, encoding: PositionEncoding) -> usize {
    let row = position.line as usize;
    if row >= rope.lines_len() {
        return rope.len();
    }
    rope.line_start_offset(row) + encoding.byte_of_column(&line_text(rope, row), position.character)
}

/// A server's range as the editor counts (characters).
fn editor_range(rope: &Rope, range: lsp::Range, encoding: PositionEncoding) -> lsp::Range {
    lsp::Range::new(
        rope.offset_to_position(byte_offset(rope, range.start, encoding)),
        rope.offset_to_position(byte_offset(rope, range.end, encoding)),
    )
}

/// The character column of a server's `column` in `line`.
fn char_column(line: &str, column: u32, encoding: PositionEncoding) -> u32 {
    line[..encoding.byte_of_column(line, column)].chars().count() as u32
}

/// A server's range in a file's `lines`, in characters.
fn text_range(lines: &[&str], range: lsp::Range, encoding: PositionEncoding) -> lsp::Range {
    let convert = |position: lsp::Position| {
        let line = lines.get(position.line as usize).copied().unwrap_or_default();
        lsp::Position::new(position.line, char_column(line, position.character, encoding))
    };
    lsp::Range::new(convert(range.start), convert(range.end))
}

/// `text` with a server's `edits` applied.
fn apply_to_text(text: &str, edits: &[lsp::TextEdit], encoding: PositionEncoding) -> String {
    let mut line_starts = vec![0];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    let offset = |position: lsp::Position| {
        let Some(&start) = line_starts.get(position.line as usize) else {
            return text.len();
        };
        let end = line_starts.get(position.line as usize + 1).map_or(text.len(), |&next| next - 1);
        let line = &text[start..end];
        let line = line.strip_suffix('\r').unwrap_or(line);
        start + encoding.byte_of_column(line, position.character)
    };
    let ranges: Vec<(Range<usize>, &str)> = edits
        .iter()
        .map(|edit| {
            let start = offset(edit.range.start);
            (start..offset(edit.range.end).max(start), edit.new_text.as_str())
        })
        .collect();
    edits::applied(text, &ranges)
}

/// A server's `locations` by file and line, as the references popover
/// lists them. `rope` is the text of `own`, the file that asked; other
/// files are read for their lines and character columns.
fn references_from(locations: Vec<lsp::Location>, rope: &Rope, own: &Path, encoding: PositionEncoding) -> Vec<Reference> {
    let mut files: HashMap<PathBuf, String> = HashMap::new();
    let mut references = Vec::with_capacity(locations.len());
    for location in locations {
        let Some(path) = uri_to_path(&location.uri) else {
            continue;
        };
        let row = location.range.start.line as usize;
        let line = if same_path(&path, own) {
            if row >= rope.lines_len() {
                continue;
            }
            line_text(rope, row)
        } else {
            let text = files.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).unwrap_or_default());
            let Some(line) = text.split('\n').nth(row) else {
                continue;
            };
            line.strip_suffix('\r').unwrap_or(line).to_owned()
        };
        let col = char_column(&line, location.range.start.character, encoding);
        references.push(Reference { path, line: location.range.start.line + 1, col: col + 1, text: line.trim().to_owned() });
    }
    references.dedup_by(|a, b| a.path == b.path && a.line == b.line && a.col == b.col);
    references
}

// Problems.

/// A server's diagnostics as the problems store keeps them. `line` gives
/// a 0-based line of the file the positions are in. Hints (faded unused
/// code, style nudges) are left out.
fn to_problems(
    path: &Path,
    diagnostics: &[lsp::Diagnostic],
    line: &dyn Fn(u32) -> String,
    encoding: PositionEncoding,
    server: &'static str,
) -> Vec<Diagnostic> {
    diagnostics
        .iter()
        .filter_map(|diagnostic| {
            let severity = match diagnostic.severity {
                None => Severity::Error,
                Some(severity) if severity == lsp::DiagnosticSeverity::ERROR => Severity::Error,
                Some(severity) if severity == lsp::DiagnosticSeverity::WARNING => Severity::Warning,
                Some(severity) if severity == lsp::DiagnosticSeverity::HINT => return None,
                Some(_) => Severity::Note,
            };
            let start = diagnostic.range.start;
            let end = diagnostic.range.end;
            let start_col = char_column(&line(start.line), start.character, encoding);
            let end_col = if end.line == start.line {
                char_column(&line(start.line), end.character, encoding)
            } else {
                char_column(&line(end.line), end.character, encoding)
            };
            let related = diagnostic
                .related_information
                .iter()
                .flatten()
                .map(|info| Related {
                    path: uri_to_path(&info.location.uri),
                    line: info.location.range.start.line + 1,
                    col: info.location.range.start.character + 1,
                    severity: Severity::Note,
                    message: info.message.clone(),
                })
                .collect();
            Some(Diagnostic {
                path: Some(path.to_path_buf()),
                line: start.line + 1,
                col: start_col + 1,
                end: Some((end.line + 1, end_col + 1)),
                severity,
                code: diagnostic.code.as_ref().map(|code| match code {
                    lsp::NumberOrString::Number(number) => number.to_string(),
                    lsp::NumberOrString::String(code) => code.clone(),
                }),
                message: diagnostic.message.trim_end().to_owned(),
                source: source_name(server, diagnostic.source.as_deref()),
                related,
            })
        })
        .collect()
}

/// The tool a server's diagnostic came from, for the problems chips:
/// clangd's own compiler errors say "clang", which the pane calls clangd.
/// Sources dove does not know of go under the server's name.
fn source_name(server: &'static str, source: Option<&str>) -> &'static str {
    const KNOWN: &[&str] = &[
        "clang-tidy",
        "clangd",
        "rustc",
        "clippy",
        "rust-analyzer",
        "gopls",
        "go",
        "vet",
        "staticcheck",
        "typescript",
        "ts",
        "eslint",
        "Pyright",
        "pyright",
        "pylsp",
        "pyflakes",
        "pycodestyle",
        "mypy",
        "ruff",
    ];
    match source.map(str::trim) {
        Some("clang") if server == "clangd" => server,
        Some(source) => KNOWN.iter().copied().find(|known| *known == source).unwrap_or(server),
        None => server,
    }
}

/// "clangd 22" from the server's version ("clangd version 22.1.8 (…)").
/// A 0.x version keeps its minor number ("rust-analyzer 0.3").
fn status_label(name: &str, version: Option<&str>) -> SharedString {
    let version = version.and_then(|version| {
        // gopls reports its build info as JSON.
        if version.trim_start().starts_with('{') {
            let info: serde_json::Value = serde_json::from_str(version).ok()?;
            let main = info.get("Main")?.get("Version")?.as_str()?;
            return Some(main.trim_start_matches('v').to_owned());
        }
        toolchains::parse_version(version)
    });
    let Some(version) = version else {
        return SharedString::from(name.to_owned());
    };
    let mut parts = version.split(['.', '-', '+']);
    let major = parts.next().unwrap_or_default();
    let short = match (major, parts.next()) {
        ("0", Some(minor)) => format!("0.{minor}"),
        _ => major.to_owned(),
    };
    format!("{name} {short}").into()
}

/// What looking for a language's server came to.
enum Lookup {
    /// Switched off in Settings.
    Off,
    Found {
        found: Found,
        compile_commands: Option<PathBuf>,
        settings: Option<serde_json::Value>,
    },
    /// Not installed: what dove would install, and what that takes.
    Missing(Option<(&'static Server, Result<Plan, Blocked>)>),
}

/// Look for `language`'s server for the workspace at `root`, as `settings`
/// say. Blocking: it looks through folders and may run programs.
fn look_up(language: &'static Language, root: &Path, settings: &crate::settings::LanguageServerSettings) -> Lookup {
    if !settings.enabled {
        return Lookup::Off;
    }
    let machine = Machine::current(&dove_os::paths::find_program);
    let custom = Custom { path: settings.path.clone(), args: settings.args.clone() };
    let Some(found) = locate::locate(registry(), language, &machine, &custom) else {
        return Lookup::Missing(offer(language, &machine));
    };
    let server = registry().server(&found.server);
    // Without the build's database clangd indexes only the open files:
    // dove makes one from the project's sources (`compile_db`).
    let compile_commands = server
        .filter(|server| server.compile_commands)
        .and_then(|_| compile_commands_dir(root).or_else(|| dove_lsp::compile_db::synthesize(root)));
    let base_settings = server.and_then(|server| server.workspace_settings(machine.servers_dir.as_deref()));
    let settings = python_workspace_settings(&found.server, root, base_settings);
    Lookup::Found { found, compile_commands, settings }
}

/// Format the editor status bar's LSP pill, appending the server's active
/// `$/progress` headline or `"loading"` while `quiescent` is false.
fn format_status_label(base: &str, work: &[String], loading: bool) -> SharedString {
    if let Some(first) = work.first().map(|item| item.trim()).filter(|item| !item.is_empty()) {
        SharedString::from(format!("{base} · {first}"))
    } else if loading {
        SharedString::from(format!("{base} · loading"))
    } else {
        SharedString::from(base.to_owned())
    }
}

/// Find the project's virtual-environment Python interpreter from
/// `pyrightconfig.json` (`venvPath` + `venv`) or a standard local folder
/// (`.venv`, `venv`, `.env`).
fn project_venv_python(root: &Path) -> Option<PathBuf> {
    if let Ok(text) = std::fs::read_to_string(root.join("pyrightconfig.json"))
        && let Ok(config) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(venv) = config.get("venv").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty())
    {
        let base = config
            .get("venvPath")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|path| root.join(path))
            .unwrap_or_else(|| root.to_path_buf());
        let python = dove_lsp::locate::venv_python(&base.join(venv));
        if python.is_file() {
            return Some(python);
        }
    }
    for dir in [".venv", "venv", ".env"] {
        let python = dove_lsp::locate::venv_python(&root.join(dir));
        if python.is_file() {
            return Some(python);
        }
    }
    None
}

/// Merge the project's `.venv` interpreter into `pyright` or `pylsp`
/// (including `pylsp_mypy`) workspace settings so imports from the project's
/// virtual environment resolve.
fn python_workspace_settings(server: &str, root: &Path, base: Option<serde_json::Value>) -> Option<serde_json::Value> {
    if !matches!(server, "pyright" | "pylsp") {
        return base;
    }
    let Some(python) = project_venv_python(root) else {
        return base;
    };
    let python = python.to_string_lossy().into_owned();
    let mut settings = match base {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    match server {
        "pyright" => {
            settings.insert("python".into(), serde_json::json!({ "pythonPath": python }));
        }
        "pylsp" => {
            settings.insert(
                "pylsp".into(),
                serde_json::json!({
                    "plugins": {
                        "jedi": { "environment": python },
                        "pylsp_mypy": { "overrides": ["--python-executable", python, true] }
                    }
                }),
            );
        }
        _ => {}
    }
    Some(serde_json::Value::Object(settings))
}

/// The server dove offers to install for `language`: the first it can
/// install here, else the first, with why it can't.
pub(crate) fn offer(language: &'static Language, machine: &Machine) -> Option<(&'static Server, Result<Plan, Blocked>)> {
    let mut first = None;
    for server in registry().servers_of(language) {
        let plan = dove_lsp::install::plan(registry(), server, machine);
        if plan.is_ok() {
            return Some((server, plan));
        }
        first.get_or_insert((server, plan));
    }
    first
}

/// Whether `found` runs from (a program or script in) `dir`.
fn runs_from(found: &Found, dir: &Path) -> bool {
    found.program.starts_with(dir) || found.args.first().is_some_and(|script| Path::new(script).starts_with(dir))
}

/// The folder of the newest `compile_commands.json` in the project: its
/// root, `build`, `build/<config>`, `out/build/<preset>` or `cmake-build-*`.
fn compile_commands_dir(root: &Path) -> Option<PathBuf> {
    let mut dirs = vec![root.to_path_buf(), root.join("build")];
    let children = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|entry| entry.path()).collect()
            })
            .unwrap_or_default()
    };
    dirs.extend(children(&root.join("build")));
    dirs.extend(children(&root.join("out").join("build")));
    dirs.extend(
        children(root).into_iter().filter(|dir| dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with("cmake-build-"))),
    );
    dirs.into_iter()
        .filter_map(|dir| {
            let modified = std::fs::metadata(dir.join("compile_commands.json")).and_then(|meta| meta.modified()).ok()?;
            Some((modified, dir))
        })
        .max_by_key(|(modified, _): &(SystemTime, PathBuf)| *modified)
        .map(|(_, dir)| dir)
}

/// Whether a whole-file format's `edits` of `rope` leave the text outside
/// `lines` (0-based, with their line breaks) as it was.
fn changes_only(rope: &Rope, edits: &[lsp::TextEdit], lines: std::ops::RangeInclusive<u32>, encoding: PositionEncoding) -> bool {
    let text = rope.to_string();
    let after = edits::applied(&text, &edits::byte_edits(rope, edits, encoding));
    let start = rope.line_start_offset(*lines.start() as usize);
    let end = if (*lines.end() as usize + 1) < rope.lines_len() { rope.line_start_offset(*lines.end() as usize + 1) } else { text.len() };
    let (before, behind) = (&text[..start], &text[end.max(start)..]);
    after.len() >= before.len() + behind.len() && after.starts_with(before) && after.ends_with(behind)
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    #[test]
    fn calls_are_listed_by_their_argument_names_and_result() {
        assert_eq!(call_summary("fn(&mut self, F) -> Task<R>", Some("spawn(${1:f})$0")).as_deref(), Some("(f) → Task<R>"));
        assert_eq!(
            call_summary("fn(&mut self, &Window, F) -> Task<R>", Some("spawn_in(${1:window}, ${2:f})$0")).as_deref(),
            Some("(window, f) → Task<R>")
        );
        assert_eq!(call_summary("fn(&self, F)", Some("spawn_detached(${1:f})$0")).as_deref(), Some("(f)"));
        // No snippet: the types stand in, generics and tuples kept whole.
        assert_eq!(
            call_summary("pub fn(map: HashMap<K, V>, (u8, u8)) -> Option<V>", None).as_deref(),
            Some("(map: HashMap<K, V>, (u8, u8)) → Option<V>")
        );
        assert_eq!(call_summary("Spawner", None), None);
    }

    fn range(a: (u32, u32), b: (u32, u32)) -> lsp::Range {
        lsp::Range::new(lsp::Position::new(a.0, a.1), lsp::Position::new(b.0, b.1))
    }

    #[test]
    fn formatting_follows_the_files_indent() {
        let two = formatting_options(Indent { tabs: false, size: 2 });
        assert_eq!((two.tab_size, two.insert_spaces), (2, true));
        let tabs = formatting_options(Indent { tabs: true, size: 8 });
        assert_eq!((tabs.tab_size, tabs.insert_spaces), (8, false));
    }

    #[test]
    fn format_selection_makes_a_whole_file_format_only_when_it_stays_in_the_selection() {
        let rope = Rope::from("use std::io;\nuse  std::fmt;\nfn main() {}\n");
        let edit = |a, b, text: &str| lsp::TextEdit::new(range(a, b), text.to_owned());
        let utf8 = PositionEncoding::Utf8;
        // Tidying line 2 alone.
        assert!(changes_only(&rope, &[edit((1, 3), (1, 5), " ")], 1..=1, utf8));
        // Sorting the imports rewrites line 1 too, even as one edit ending on line 2.
        assert!(!changes_only(&rope, &[edit((0, 0), (1, 14), "use std::fmt;\nuse std::io;")], 1..=1, utf8));
        assert!(!changes_only(&rope, &[edit((0, 8), (0, 10), "fmt"), edit((1, 9), (1, 12), "io")], 1..=1, utf8));
        assert!(changes_only(&rope, &[edit((2, 0), (2, 0), "\n")], 2..=2, utf8));
    }

    /// An editor showing `text` as `path`, attached the way a file pane does.
    fn attached_editor(path: &str, text: &str, cx: &mut App) -> (WindowHandle<EditorState>, Option<LspDocument>) {
        let mut document = None;
        let window = cx
            .open_window(WindowOptions::default(), |window, cx| {
                let editor = cx.new(|cx| EditorState::new(window, cx).default_value(text.to_owned()));
                document = attach(&editor, Path::new(path), Path::new("."), WeakEntity::new_invalid(), window, cx);
                editor
            })
            .expect("the test platform opens windows");
        (window, document)
    }

    /// Plain text has no server: its editors complete the words of the
    /// open plain text documents.
    #[test]
    fn files_without_a_server_complete_words() {
        let cx = gpui_test::TestAppContext::single();
        let completions = cx.update(|cx| {
            gpui_kit::init(cx);
            let (_other, other_doc) = attached_editor("other.txt", "elsewhere written", cx);
            let (notes, notes_doc) = attached_editor("notes.txt", "nearby words\nnea", cx);
            assert!(other_doc.is_none() && notes_doc.is_none());
            notes
                .update(cx, |editor, window, cx| {
                    let provider = editor.lsp().completion_provider.clone().expect("a words provider");
                    assert!(provider.is_completion_trigger(0, "a", cx));
                    assert!(!provider.is_completion_trigger(0, ".", cx));
                    let text = editor.text().clone();
                    let context = lsp::CompletionContext { trigger_kind: lsp::CompletionTriggerKind::INVOKED, trigger_character: None };
                    provider.completions(&text, text.len(), context, window, cx)
                })
                .unwrap()
        });
        cx.run_until_parked();
        let lsp::CompletionResponse::Array(items) = smol::block_on(completions).unwrap() else {
            panic!("expected items");
        };
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["words", "nearby", "elsewhere", "written"]);
        assert!(items.iter().all(|item| item.kind == Some(lsp::CompletionItemKind::TEXT)));
    }

    #[test]
    fn resolved_fields_fill_in_the_item() {
        let edit = lsp::TextEdit::new(range((0, 0), (0, 0)), "use std::fmt;\n".into());
        let item = lsp::CompletionItem {
            label: "fmt".into(),
            sort_text: Some("0001".into()),
            text_edit: Some(lsp::CompletionTextEdit::Edit(lsp::TextEdit::new(range((3, 4), (3, 6)), "fmt".into()))),
            ..Default::default()
        };
        let resolved = lsp::CompletionItem {
            label: "fmt (resolved)".into(),
            detail: Some("mod fmt".into()),
            additional_text_edits: Some(vec![edit.clone()]),
            ..Default::default()
        };
        let merged = merge_resolved(item.clone(), resolved);
        assert_eq!(merged.label, "fmt");
        assert_eq!(merged.sort_text, item.sort_text);
        assert_eq!(merged.text_edit, item.text_edit);
        assert_eq!(merged.detail.as_deref(), Some("mod fmt"));
        assert_eq!(merged.additional_text_edits, Some(vec![edit]));
    }

    #[test]
    fn positions_round_trip_through_the_rope() {
        let rope = Rope::from("int é = 1;\n  flush(lock);\n");
        for encoding in [PositionEncoding::Utf8, PositionEncoding::Utf16, PositionEncoding::Utf32] {
            let offset = "int é = 1;\n  ".len();
            let position = lsp_position(&rope, offset, encoding);
            assert_eq!(position, lsp::Position::new(1, 2));
            assert_eq!(byte_offset(&rope, position, encoding), offset);
        }
        // After the 'é': 5 bytes, 5 UTF-16 units, 5 characters in.
        let after = "int é".len();
        assert_eq!(lsp_position(&rope, after, PositionEncoding::Utf8).character, 6);
        assert_eq!(lsp_position(&rope, after, PositionEncoding::Utf16).character, 5);
        let editor = editor_range(&rope, range((0, 6), (0, 6)), PositionEncoding::Utf8);
        assert_eq!(editor.start, lsp::Position::new(0, 5));
        assert_eq!(byte_offset(&rope, lsp::Position::new(9, 0), PositionEncoding::Utf8), rope.len());
    }

    #[test]
    fn edits_apply_last_first() {
        let text = "a\r\nfoo(x);\nbar\n";
        let edits = vec![
            lsp::TextEdit::new(range((1, 0), (1, 3)), "flush_locked".into()),
            lsp::TextEdit::new(range((0, 0), (0, 0)), "#include <mutex>\n".into()),
            lsp::TextEdit::new(range((0, 0), (0, 0)), "// two\n".into()),
            lsp::TextEdit::new(range((2, 3), (2, 3)), "!".into()),
        ];
        assert_eq!(apply_to_text(text, &edits, PositionEncoding::Utf16), "#include <mutex>\n// two\na\r\nflush_locked(x);\nbar!\n");
    }

    #[test]
    fn diagnostics_become_problems() {
        let line = |row: u32| ["    flush(lock);", "é x;"][row as usize].to_owned();
        let mut error = lsp::Diagnostic::new_simple(range((0, 4), (0, 9)), "no matching member function for call to 'flush'\n".into());
        error.severity = Some(lsp::DiagnosticSeverity::ERROR);
        error.source = Some("clang".into());
        error.code = Some(lsp::NumberOrString::String("ovl_no_viable_member_function_in_call".into()));
        let mut tidy = lsp::Diagnostic::new_simple(range((1, 3), (1, 4)), "variable 'x' is never read".into());
        tidy.severity = Some(lsp::DiagnosticSeverity::WARNING);
        tidy.source = Some("clang-tidy".into());
        let mut hint = tidy.clone();
        hint.severity = Some(lsp::DiagnosticSeverity::HINT);
        let path = Path::new("/src/render/queue.cpp");
        let problems = to_problems(path, &[error, tidy, hint], &line, PositionEncoding::Utf8, "clangd");
        assert_eq!(problems.len(), 2);
        assert_eq!((problems[0].line, problems[0].col, problems[0].end), (1, 5, Some((1, 10))));
        assert_eq!(problems[0].source, "clangd");
        assert_eq!(problems[0].message, "no matching member function for call to 'flush'");
        assert_eq!(problems[0].code.as_deref(), Some("ovl_no_viable_member_function_in_call"));
        // Byte 3 of "é x;" is character 2.
        assert_eq!((problems[1].line, problems[1].col), (2, 3));
        assert_eq!(problems[1].source, "clang-tidy");
        assert_eq!(problems[1].severity, Severity::Warning);
    }

    #[test]
    fn labels() {
        assert_eq!(
            status_label("clangd", Some("clangd version 22.1.8 (https://github.com/llvm/llvm-project.git ca79)")).to_string(),
            "clangd 22"
        );
        assert_eq!(status_label("rust-analyzer", Some("0.3.2593-standalone")).to_string(), "rust-analyzer 0.3");
        assert_eq!(
            status_label("gopls", Some(r#"{"GoVersion":"go1.26","Main":{"Path":"golang.org/x/tools/gopls","Version":"v0.20.0"}}"#))
                .to_string(),
            "gopls 0.20"
        );
        assert_eq!(status_label("pylsp", None).to_string(), "pylsp");
        assert_eq!(source_name("clangd", Some("clang")), "clangd");
        assert_eq!(source_name("rust-analyzer", Some("rustc")), "rustc");
        assert_eq!(source_name("gopls", None), "gopls");
    }

    #[test]
    fn opening_a_member_crate_file_reuses_the_workspace_server() {
        let rust = registry().language("rust").unwrap();
        let store = LspStore {
            entries: vec![test_entry(rust, "/tmp/feat-rust", ServerStatus::Running)],
            agent_edits: HashMap::new(),
            plain: HashMap::new(),
            idle_timeout: IDLE_SHUTDOWN,
        };
        let member_root = Path::new("/tmp/feat-rust/crates/calc");
        let member_file = Path::new("/tmp/feat-rust/crates/calc/src/lib.rs");
        assert_eq!(store.find_entry(rust, member_root, Some(member_file)), Some(0));
        let other_root = Path::new("/tmp/other-rust");
        let other_file = Path::new("/tmp/other-rust/src/lib.rs");
        assert_eq!(store.find_entry(rust, other_root, Some(other_file)), None);
    }

    #[test]
    fn status_label_shows_indexing_or_loading_while_server_is_busy() {
        assert_eq!(format_status_label("rust-analyzer", &[], false).as_ref(), "rust-analyzer");
        assert_eq!(format_status_label("rust-analyzer", &[], true).as_ref(), "rust-analyzer · loading");
        assert_eq!(
            format_status_label("rust-analyzer", &["Indexing: 3/9 (core) 33%".into()], true).as_ref(),
            "rust-analyzer · Indexing: 3/9 (core) 33%"
        );
    }

    #[test]
    fn python_servers_pick_up_the_projects_venv() {
        let dir = std::env::temp_dir().join(format!("dove-py-venv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let python = dove_lsp::locate::venv_python(&dir.join(".venv"));
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();

        let pyright = python_workspace_settings("pyright", &dir, None).unwrap();
        assert_eq!(pyright["python"]["pythonPath"], python.to_string_lossy().as_ref());

        let pylsp = python_workspace_settings("pylsp", &dir, None).unwrap();
        assert_eq!(pylsp["pylsp"]["plugins"]["jedi"]["environment"], python.to_string_lossy().as_ref());
        assert_eq!(pylsp["pylsp"]["plugins"]["pylsp_mypy"]["overrides"][1], python.to_string_lossy().as_ref());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_all_notifies_only_when_stopping_an_active_entry() {
        use std::cell::Cell;
        let rust = registry().language("rust").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let notifications = Rc::new(Cell::new(0usize));
        let notifications_seen = notifications.clone();
        let store = cx.update(|cx| {
            let store = cx.new(|_| LspStore {
                entries: vec![Entry {
                    language: rust,
                    root: PathBuf::from("/tmp/idle-lsp-test"),
                    spec: None,
                    found: None,
                    offer: None,
                    status: ServerStatus::Running,
                    server: None,
                    info: None,
                    label: None,
                    docs: HashMap::new(),
                    diagnostics: HashMap::new(),
                    published: HashMap::new(),
                    _detect: None,
                    _events: None,
                    idle_shutdown: None,
                }],
                agent_edits: HashMap::new(),
                plain: HashMap::new(),
                idle_timeout: IDLE_SHUTDOWN,
            });
            cx.observe(&store, move |_, _| {
                notifications_seen.set(notifications_seen.get() + 1);
            })
            .detach();
            store
        });
        cx.update(|cx| store.update(cx, |store, cx| store.stop_all(cx)));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| store.read(cx).entries[0].status.clone()), ServerStatus::Stopped);
        assert_eq!(notifications.get(), 1, "stopping an active entry notifies observers once");

        cx.update(|cx| store.update(cx, |store, cx| store.stop_all(cx)));
        cx.run_until_parked();
        assert_eq!(notifications.get(), 1, "repeated idle stop_all calls do not notify when nothing was stopped");
    }

    fn test_entry(language: &'static Language, root: impl Into<PathBuf>, status: ServerStatus) -> Entry {
        Entry {
            language,
            root: root.into(),
            spec: None,
            found: None,
            offer: None,
            status,
            server: None,
            info: None,
            label: None,
            docs: HashMap::new(),
            diagnostics: HashMap::new(),
            published: HashMap::new(),
            _detect: None,
            _events: None,
            idle_shutdown: None,
        }
    }

    #[test]
    fn stop_project_only_stops_unused_servers_under_closed_root() {
        let rust = registry().language("rust").unwrap();
        let cpp = registry().language("c").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let project_a = PathBuf::from("/tmp/project-a");
        let nested_a = project_a.join("crates/sub");
        let project_b = PathBuf::from("/tmp/project-b");
        let held_path = project_a.join("src/main.rs");
        let held_uri = path_to_uri(&held_path);

        let store = cx.update(|cx| {
            let mut held_entry = test_entry(rust, &project_a, ServerStatus::Running);
            held_entry.docs.insert(
                held_uri.as_str().to_owned(),
                Doc {
                    path: held_path.clone(),
                    uri: held_uri,
                    language_id: "rust",
                    version: 1,
                    editors: Vec::new(),
                    synced: None,
                    held: Some(Held { text: Rope::from("fn main() {}"), holds: 1 }),
                },
            );
            cx.new(|_| LspStore {
                entries: vec![
                    test_entry(cpp, &nested_a, ServerStatus::Running),
                    test_entry(rust, &project_b, ServerStatus::Running),
                    held_entry,
                ],
                agent_edits: HashMap::new(),
                plain: HashMap::new(),
                idle_timeout: IDLE_SHUTDOWN,
            })
        });

        cx.update(|cx| store.update(cx, |store, cx| store.stop_project(&project_a, cx)));
        cx.run_until_parked();

        cx.update(|cx| {
            let store = store.read(cx);
            assert_eq!(store.entries[0].status, ServerStatus::Stopped, "unused nested server in closed project stops");
            assert_eq!(store.entries[1].status, ServerStatus::Running, "server in another open project stays running");
            assert_eq!(store.entries[2].status, ServerStatus::Running, "server with an active hold stays running");
        });
    }

    #[test]
    fn idle_timer_stops_server_after_last_hold_releases_and_cancels_on_reuse() {
        let rust = registry().language("rust").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let root = PathBuf::from("/tmp/idle-timer-project");
        let path = root.join("src/lib.rs");
        let uri = path_to_uri(&path);
        let uri_key = uri.as_str().to_owned();

        let store = cx.update(|cx| {
            cx.new(|_| LspStore {
                entries: vec![test_entry(rust, &root, ServerStatus::Running)],
                agent_edits: HashMap::new(),
                plain: HashMap::new(),
                idle_timeout: Duration::from_secs(30),
            })
        });

        // Hold then release: starts the 30s idle timer.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.hold(rust, &root, &path, uri.clone(), "rust", Rope::from("pub fn a() {}"), cx);
                store.release(0, &uri_key, false, cx);
            });
        });
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| store.read(cx).entries[0].status.clone()), ServerStatus::Running, "stays warm before timeout");

        // Re-holding cancels the pending idle timer.
        cx.update(|cx| {
            store.update(cx, |store, cx| {
                store.hold(rust, &root, &path, uri.clone(), "rust", Rope::from("pub fn a() {}"), cx);
            });
        });
        cx.executor().advance_clock(Duration::from_secs(60));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| store.read(cx).entries[0].status.clone()),
            ServerStatus::Running,
            "cancelled timer does not stop held server"
        );

        // Releasing again and letting the full timeout elapse shuts it down.
        cx.update(|cx| store.update(cx, |store, cx| store.release(0, &uri_key, false, cx)));
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| store.read(cx).entries[0].status.clone()), ServerStatus::Stopped, "idle server stops after timeout");
    }

    #[test]
    fn refresh_does_not_restart_stopped_unused_servers() {
        let rust = registry().language("rust").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let store = cx.update(|cx| {
            cx.new(|_| LspStore {
                entries: vec![
                    test_entry(rust, "/tmp/closed-repo", ServerStatus::Stopped),
                    test_entry(rust, "/tmp/idle-running-repo", ServerStatus::Running),
                ],
                agent_edits: HashMap::new(),
                plain: HashMap::new(),
                idle_timeout: IDLE_SHUTDOWN,
            })
        });

        cx.update(|cx| store.update(cx, |store, cx| store.refresh(Some("rust"), None, cx)));
        cx.run_until_parked();

        cx.update(|cx| {
            let store = store.read(cx);
            assert_eq!(store.entries[0].status, ServerStatus::Stopped, "stopped unused entry stays stopped on refresh");
            assert_eq!(store.entries[1].status, ServerStatus::Stopped, "active unused entry stops instead of restarting on refresh");
        });
    }

    #[test]
    fn refresh_visibility_hibernates_unused_server_after_idle_timeout() {
        let rust = registry().language("rust").unwrap();
        let cx = gpui_test::TestAppContext::single();
        let store = cx.update(|cx| {
            cx.new(|_| LspStore {
                entries: vec![test_entry(rust, "/tmp/bg-repo", ServerStatus::Running)],
                agent_edits: HashMap::new(),
                plain: HashMap::new(),
                idle_timeout: Duration::from_secs(30),
            })
        });

        cx.update(|cx| store.update(cx, |store, cx| store.refresh_visibility(cx)));
        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| store.read(cx).entries[0].status.clone()), ServerStatus::Running);

        cx.executor().advance_clock(Duration::from_secs(15));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| store.read(cx).entries[0].status.clone()),
            ServerStatus::Stopped,
            "background-only server should stop after idle timeout"
        );
    }

    #[cfg(windows)]
    #[test]
    fn server_root_matches_windows_drive_case_insensitively() {
        let rust = registry().language("rust").unwrap();
        let project = Path::new(r"C:\Projects\dove");
        let file = Path::new(r"c:\projects\dove\crates\dove\src\main.rs");
        assert_eq!(server_root(rust, file, project), project);
    }
}
