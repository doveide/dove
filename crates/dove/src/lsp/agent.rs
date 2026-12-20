//! The agents' `lsp` tool inside dove: it asks the servers the editor runs,
//! so an agent and the user see the same rust-analyzer, with the editor's
//! text for files open in it. The tool runs on a tool thread; everything it
//! needs from the store is a job run on the UI thread.
//!
//! A file the agent asks about is held open ([`LspStore::hold`]) with its
//! text on disk for the call, unless an editor shows it; a code action's
//! command sends its edits to the agent ([`LspStore::agent_edits`]), which
//! writes them the way its `edit` tool does. A file the agent wrote is held
//! open with its new text while the agent waits for what the server says
//! about it ([`LspBackend::push`]), when the server already runs.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Duration,
};

use dove_agent::tools::lsp::{
    EditCapture, FileDiagnostics, FileReport, Language, LspBackend, OpenDoc, Published, Pushed, Ready, Server, root_for,
};

use super::*;

/// How long a job may wait for the UI thread.
const UI_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a check after an agent's write waits for the UI thread: it
/// waits briefly for the server as a whole.
const QUICK_TIMEOUT: Duration = Duration::from_millis(500);

type Job = Box<dyn FnOnce(&mut App) + Send>;

/// Make the editor's servers the ones agents ask. Once per process.
pub fn serve_agents(cx: &mut App) {
    if dove_agent::tools::lsp::installed() {
        return;
    }
    let (jobs, queue) = smol::channel::unbounded::<Job>();
    cx.spawn(async move |cx| {
        while let Ok(job) = queue.recv().await {
            cx.update(|cx| job(cx));
        }
    })
    .detach();
    dove_agent::tools::lsp::install(Arc::new(EditorServers { jobs }));
}

struct EditorServers {
    jobs: smol::channel::Sender<Job>,
}

impl EditorServers {
    /// Run `job` on the UI thread and wait for its answer.
    fn call<R: Send + 'static>(&self, job: impl FnOnce(&mut App) -> R + Send + 'static) -> Result<R, String> {
        self.call_within(UI_TIMEOUT, job)
    }

    fn call_within<R: Send + 'static>(&self, timeout: Duration, job: impl FnOnce(&mut App) -> R + Send + 'static) -> Result<R, String> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.jobs
            .send_blocking(Box::new(move |cx| {
                let _ = reply.send(job(cx));
            }))
            .map_err(|_| "dove is closing.".to_owned())?;
        answer.recv_timeout(timeout).map_err(|_| "dove's window didn't answer in time.".to_owned())
    }

    /// Run `job` on the UI thread without waiting.
    fn post(jobs: &smol::channel::Sender<Job>, job: impl FnOnce(&mut App) + Send + 'static) {
        let _ = jobs.send_blocking(Box::new(job));
    }
}

/// The entry's server when it runs, else what it is doing or why it can't.
fn entry_server(entry: &Entry, key: usize) -> Result<Ready<Server>, String> {
    let name = entry.name();
    match &entry.status {
        ServerStatus::Missing => {
            Err(format!("{name} isn't installed (opening a {} file in dove offers to install it).", entry.language.name))
        }
        ServerStatus::Failed(reason) => Err(format!("{name} failed: {reason}")),
        ServerStatus::Stopped => Err(format!("{name} was stopped.")),
        ServerStatus::Disabled => Err(format!("{name} is switched off in dove's Settings › Toolchains.")),
        ServerStatus::Running => Ok(match entry.running() {
            Some((client, info)) => Ready::Ready(Server { id: key, name: name.to_owned(), client, info }),
            None => Ready::Starting(format!("{name} is starting")),
        }),
        ServerStatus::Detecting | ServerStatus::Starting | ServerStatus::Restarting => Ok(Ready::Starting(format!("{name} is starting"))),
    }
}

/// What [`agent_wrote`] did: the entry, its server's name, whether the
/// server had the file open, what it had published for it, and whether the
/// file is held for the agent (and must be let go).
type Wrote = (usize, String, bool, FileReport, bool);

/// The entry whose server already runs and is ready for `path` (at `root`,
/// else at the deepest root holding the file), and that server. Nothing
/// starts.
fn running_for(store: &LspStore, path: &Path, root: &Path) -> Option<(usize, Server)> {
    let language = registry().language_for_path(path)?;
    let keys: Vec<usize> = (0..store.entries.len()).filter(|&key| std::ptr::eq(store.entries[key].language, language)).collect();
    let key = keys[root_for(keys.iter().map(|&key| store.entries[key].root.as_path()), root, path)?];
    match entry_server(&store.entries[key], key) {
        Ok(Ready::Ready(server)) => Some((key, server)),
        _ => None,
    }
}

fn report_of(entry: &Entry, uri_key: &str) -> FileReport {
    FileReport {
        generation: entry.published.get(uri_key).copied().unwrap_or(0),
        diagnostics: entry
            .diagnostics
            .get(uri_key)
            .map(|diagnostics| {
                diagnostics.iter().filter(|diagnostic| diagnostic.severity != Some(lsp::DiagnosticSeverity::HINT)).cloned().collect()
            })
            .unwrap_or_default(),
    }
}

/// An agent wrote `text` to `path`: give the server already running for it
/// the new text, holding the file open, and tell it the file was saved.
/// `None` when no server is ready, or an editor shows the file with other
/// text (the server has the editor's, which stands).
fn agent_wrote(store: &mut LspStore, path: &Path, root: &Path, text: &str) -> Option<Wrote> {
    let (key, server) = running_for(store, path, root)?;
    if server.info.sync_kind() == lsp::TextDocumentSyncKind::NONE {
        return None;
    }
    let uri = path_to_uri(path);
    let uri_key = uri.as_str().to_owned();
    store.cancel_idle(key);
    let entry = &mut store.entries[key];
    let language = entry.language;
    let before = report_of(entry, &uri_key);
    let include = server.info.save_includes_text().then(|| text.to_owned());
    if let Some(doc) = entry.docs.get(&uri_key)
        && doc.editors.iter().any(|editor| editor.editor.upgrade().is_some())
    {
        if !doc.synced.as_ref().is_some_and(|synced| lf(&synced.to_string()) == text) {
            return None;
        }
        let _ = server.client.did_save(uri, include);
        return Some((key, server.name, true, before, false));
    }
    let doc = entry.docs.entry(uri_key).or_insert_with(|| Doc {
        path: path.to_path_buf(),
        uri: uri.clone(),
        language_id: document_id(language, path),
        version: 0,
        editors: Vec::new(),
        synced: None,
        held: None,
    });
    let rope = Rope::from(text);
    // A view holding the file sees the file's text from now on.
    match &mut doc.held {
        Some(held) => {
            held.holds += 1;
            held.text = rope.clone();
        }
        None => doc.held = Some(Held { text: rope.clone(), holds: 1 }),
    }
    let was_open = doc.synced.is_some();
    if !was_open {
        doc.version += 1;
        let _ = server.client.did_open(uri.clone(), doc.language_id, doc.version, text.to_owned());
    } else if doc.synced.as_ref() != Some(&rope) {
        doc.version += 1;
        let change = lsp::TextDocumentContentChangeEvent { range: None, range_length: None, text: text.to_owned() };
        let _ = server.client.did_change(uri.clone(), doc.version, vec![change]);
    }
    doc.synced = Some(rope);
    let _ = server.client.did_save(uri, include);
    Some((key, server.name, was_open, before, true))
}

fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

impl LspBackend for EditorServers {
    fn open(&self, path: &Path, root: &Path) -> Result<Ready<OpenDoc>, String> {
        let raw = std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let disk = lf(raw.strip_prefix('\u{feff}').unwrap_or(&raw));
        let (path, root) = (path.to_path_buf(), root.to_path_buf());
        let gone = Arc::new(std::sync::Mutex::new(false));
        let opened = {
            let path = path.clone();
            let gone_in = gone.clone();
            self.call(move |cx| -> Result<Ready<(Server, String)>, String> {
                if *gone_in.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
                    return Err("timed out before opening document".to_owned());
                }
                let language = registry()
                    .language_for_path(&path)
                    .filter(|language| language_settings(&language.id).enabled)
                    .ok_or_else(|| format!("No language server covers {}.", path.display()))?;
                let root = server_root(language, &path, &root);
                store(cx).update(cx, |store, cx| {
                    let key = store.entry_for(language, &root, Some(&path), cx);
                    let server = match entry_server(&store.entries[key], key)? {
                        Ready::Ready(server) => server,
                        Ready::Starting(status) => return Ok(Ready::Starting(status)),
                    };
                    if *gone_in.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
                        return Err("timed out before holding document".to_owned());
                    }
                    let uri = path_to_uri(&path);
                    store.hold(language, &root, &path, uri.clone(), document_id(language, &path), Rope::from(disk.as_str()), cx);
                    // An editor's text stands over the file's.
                    let synced = store.entries[key]
                        .docs
                        .get(uri.as_str())
                        .and_then(|doc| doc.synced.as_ref())
                        .map(|rope| lf(&rope.to_string()))
                        .unwrap_or(disk);
                    Ok(Ready::Ready((server, synced)))
                })
            })
        };
        let opened = match opened {
            Ok(inner) => inner?,
            Err(err) => {
                *gone.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                return Err(err);
            }
        };
        let (server, text) = match opened {
            Ready::Ready(opened) => opened,
            Ready::Starting(status) => return Ok(Ready::Starting(status)),
        };
        let jobs = self.jobs.clone();
        let key = server.id;
        let uri_key = path_to_uri(&path).as_str().to_owned();
        let release = Box::new(move || {
            Self::post(&jobs, move |cx| store(cx).update(cx, |store, cx| store.release(key, &uri_key, false, cx)));
        });
        Ok(Ready::Ready(OpenDoc::new(server, path, text, release)))
    }

    fn server(&self, language: Language, root: &Path) -> Result<Ready<Server>, String> {
        // The agent tool's languages go by the editor's names, which are
        // the registry's but for C/C++ ("c" covers "cpp") and TypeScript
        // ("typescript" covers "tsx" and "javascript").
        let id = match language.name() {
            "cpp" => "c",
            "tsx" | "javascript" => "typescript",
            other => other,
        };
        let language = registry()
            .language(id)
            .filter(|language| language_settings(&language.id).enabled)
            .ok_or_else(|| format!("dove runs no language server for {}.", language.name()))?;
        let root = root.to_path_buf();
        self.call(move |cx| {
            store(cx).update(cx, |store, cx| {
                let key = store.entry_for(language, &root, None, cx);
                store.schedule_idle_if_unused(key, cx);
                entry_server(&store.entries[key], key)
            })
        })?
    }

    fn saved(&self, doc: &OpenDoc) {
        let key = doc.server.id;
        let uri_key = doc.uri.as_str().to_owned();
        let _ = self.call(move |cx| store(cx).update(cx, |store, cx| store.saved(key, &uri_key, cx)));
    }

    fn published(&self, root: &Path) -> Published {
        let root: PathBuf = root.to_path_buf();
        self.call(move |cx| {
            let entity = store(cx);
            let store = entity.read(cx);
            let mut generation = 0;
            let mut files = Vec::new();
            for entry in store.entries.iter().filter(|entry| same_path(&entry.root, &root)) {
                generation += entry.published.values().sum::<u64>();
                for (uri, diagnostics) in &entry.diagnostics {
                    let Some(path) = uri.parse::<lsp::Uri>().ok().as_ref().and_then(uri_to_path) else {
                        continue;
                    };
                    let diagnostics: Vec<lsp::Diagnostic> = diagnostics
                        .iter()
                        .filter(|diagnostic| diagnostic.severity != Some(lsp::DiagnosticSeverity::HINT))
                        .cloned()
                        .collect();
                    if !diagnostics.is_empty() {
                        files.push(FileDiagnostics { path, server: entry.name().to_owned(), diagnostics });
                    }
                }
            }
            Published { generation, files }
        })
        .unwrap_or(Published { generation: 0, files: Vec::new() })
    }

    fn capture_edits(&self, server: &Server) -> EditCapture {
        let (sender, receiver) = smol::channel::unbounded();
        let key = server.id;
        let _ = self.call(move |cx| store(cx).update(cx, |store, _| store.agent_edits.insert(key, sender)));
        let jobs = self.jobs.clone();
        EditCapture::new(
            receiver,
            Box::new(move || {
                Self::post(&jobs, move |cx| {
                    store(cx).update(cx, |store, _| store.agent_edits.remove(&key));
                });
            }),
        )
    }

    fn push(&self, path: &Path, root: &Path, text: &str) -> Option<Pushed> {
        let uri_key = path_to_uri(path).as_str().to_owned();
        let (path, root, text) = (path.to_path_buf(), root.to_path_buf(), text.to_owned());
        let (reply, answer) = mpsc::sync_channel::<Option<Wrote>>(1);
        // Set once the agent stopped waiting: a hold taken after that is let
        // go at once.
        let gone = Arc::new(std::sync::Mutex::new(false));
        {
            let gone = gone.clone();
            let uri_key = uri_key.clone();
            self.jobs
                .send_blocking(Box::new(move |cx| {
                    let wrote = store(cx).update(cx, |store, _| agent_wrote(store, &path, &root, &text));
                    // Held across the answer, so the agent can't stop
                    // waiting between the check and the send.
                    let gone = gone.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !*gone {
                        let _ = reply.send(wrote);
                    } else if let Some((key, .., true)) = wrote {
                        drop(gone);
                        store(cx).update(cx, |store, cx| store.release(key, &uri_key, false, cx));
                    }
                }))
                .ok()?;
        }
        let wrote = match answer.recv_timeout(QUICK_TIMEOUT) {
            Ok(wrote) => wrote,
            Err(_) => {
                *gone.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
                // It may have come just now.
                answer.try_recv().ok().flatten()
            }
        };
        let (key, server, was_open, before, held) = wrote?;
        let jobs = self.jobs.clone();
        let release: Box<dyn FnOnce() + Send> = if held {
            Box::new(move || {
                Self::post(&jobs, move |cx| store(cx).update(cx, |store, cx| store.release(key, &uri_key, false, cx)));
            })
        } else {
            Box::new(|| {})
        };
        Some(Pushed::new(server, was_open, before, release))
    }

    fn report(&self, path: &Path, root: &Path) -> Option<FileReport> {
        let uri_key = path_to_uri(path).as_str().to_owned();
        let (path, root) = (path.to_path_buf(), root.to_path_buf());
        self.call_within(QUICK_TIMEOUT, move |cx| {
            let entity = store(cx);
            let store = entity.read(cx);
            let (key, _) = running_for(store, &path, &root)?;
            Some(report_of(&store.entries[key], &uri_key))
        })
        .ok()
        .flatten()
    }
}
