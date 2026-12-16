//! The library functions of a project's binaries: one [`Libraries`] per
//! [`BinarySession`], holding per binary the matching run and its proposal
//! (the document shows them; closing its tab keeps them), the names
//! brought in or sent out, and which functions were named from a library
//! (the sidebar reads them: [`Libraries::library_name`]).
//!
//! Matching: the sets of the toolchains on this computer are built (or
//! read from their cache) off the UI thread ([`dove_binary::libsets`]);
//! Linux and macOS have neither Visual Studio nor the Windows SDK, so there
//! the engine builds the sets of the static libraries it finds (libc.a).
//! `apply_signatures` matches them, `signature_matches` lists every matched
//! row, and the run is cleared again (`apply_signatures` `clear`), so no
//! answer shows a library name until you name the functions. Naming writes
//! the checked names as your saved function names (`annotate`, one batch
//! per library, author `library:<set>`); Undo takes them back.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use dove_binary::{
    Client, Engine,
    libsets::{self, Source},
    stage,
    wire::{
        annotations::{self as annotations_wire, Written},
        common::{ReplyError, reply_error},
        interop::{self, DebugInfo, ExportFormat, ExportPage, ImportFormat, ImportStatus, Imported},
        libsig::{self, Applied, MatchPage},
        settle::{PREPARING_RETRY_MS, Settled, settle},
    },
};
use gpui_kit::*;
use serde_json::{Value, json};

use super::model::{self, Proposal};
use crate::binary::{
    learn::Learn,
    session::{self, BinaryKey, BinarySession, SessionEvent},
};

/// How often the progress of reading library files is shown.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);
/// The longest wait between two calls while the engine prepares.
const LONGEST_WAIT: Duration = Duration::from_secs(1);

/// Where a matching run stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Stage {
    /// Not run, or put away (Cancel).
    #[default]
    Idle,
    /// Reading the toolchains' library files: (files done, files in all).
    Reading {
        done: usize,
        total: usize,
    },
    Matching,
    /// Neither Visual Studio nor the Windows SDK is installed here (off
    /// Windows: no static library the engine found fits the binary).
    NoToolchain,
    /// Matched nothing: (function starts checked, where the sets came from).
    NoMatches {
        checked: usize,
        description: String,
    },
    Failed(SharedString),
    Proposal(Proposal),
    /// The checked functions are being named.
    Naming(Proposal),
    /// Named: how many, from where, and how to take it back.
    Named(Named),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub count: usize,
    pub description: String,
    pub undo: Vec<(u64, Option<String>)>,
    pub undoing: bool,
    pub error: Option<SharedString>,
}

/// Names brought in, as the document's left column shows them instead of
/// the matches until you're done.
#[derive(Clone, Debug, PartialEq)]
pub enum Io {
    /// Reading the file: its name.
    Reading(SharedString),
    /// What the file would change; nothing is written until you bring
    /// them in.
    Preview(Preview),
    /// Writing them.
    Bringing(Preview),
    Done {
        title: SharedString,
        detail: SharedString,
    },
    Failed {
        title: SharedString,
        detail: SharedString,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub file: SharedString,
    pub text: Arc<String>,
    pub format: Option<ImportFormat>,
    pub imported: Imported,
}

/// A function named from a library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryName {
    pub name: SharedString,
    /// The library as the Library column says it ("vcruntime").
    pub library: SharedString,
}

/// One binary's library functions.
#[derive(Default)]
pub struct Binary {
    pub stage: Stage,
    pub io: Option<Io>,
    /// Functions named from a library, by start.
    named: HashMap<u64, LibraryName>,
    run: Option<Task<()>>,
    ticker: Option<Task<()>>,
    io_task: Option<Task<()>>,
}

/// The library functions of a project's binaries.
pub struct Libraries {
    session: WeakEntity<BinarySession>,
    binaries: HashMap<BinaryKey, Binary>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
struct Registry(Vec<(WeakEntity<BinarySession>, Entity<Libraries>)>);

impl Global for Registry {}

/// The open binary's connection, ID and architecture label.
struct Target {
    client: Client,
    id: String,
    architecture: SharedString,
}

impl Libraries {
    /// The project's `Libraries`, made on first use.
    pub fn of(session: &Entity<BinarySession>, cx: &mut App) -> Entity<Libraries> {
        let registry = cx.default_global::<Registry>();
        registry.0.retain(|(session, _)| session.upgrade().is_some());
        if let Some((_, libraries)) = registry.0.iter().find(|(known, _)| known.entity_id() == session.entity_id()) {
            return libraries.clone();
        }
        let libraries = cx.new(|cx| Libraries::new(session, cx));
        cx.default_global::<Registry>().0.push((session.downgrade(), libraries.clone()));
        libraries
    }

    fn new(session: &Entity<BinarySession>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(session, |this, _, event: &SessionEvent, cx| match event {
            SessionEvent::Ready(key) => this.read_names(*key, cx),
            SessionEvent::Closed(key) => {
                this.binaries.remove(key);
                cx.notify();
            }
            _ => {}
        })];
        let mut this = Self { session: session.downgrade(), binaries: HashMap::new(), _subscriptions: subscriptions };
        let open: Vec<BinaryKey> = session.read(cx).binaries().iter().filter(|binary| binary.is_ready()).map(|binary| binary.key).collect();
        for key in open {
            this.read_names(key, cx);
        }
        this
    }

    // ---- What the views read ----

    pub fn binary(&self, key: BinaryKey) -> Option<&Binary> {
        self.binaries.get(&key)
    }

    /// The library function at `address` of binary `key` was named from,
    /// when Dove named it from a library (the sidebar's mark).
    pub fn library_name(&self, key: BinaryKey, address: u64) -> Option<&LibraryName> {
        self.binaries.get(&key)?.named.get(&address)
    }

    fn target(&self, key: BinaryKey, cx: &App) -> Option<Target> {
        let session = self.session.upgrade()?;
        let binary = session.read(cx).get(key)?;
        Some(Target {
            client: binary.client.clone()?,
            id: binary.binary_id.clone()?,
            architecture: binary.facts.as_ref().map(|facts| facts.architecture.clone()).unwrap_or_default(),
        })
    }

    fn entry(&mut self, key: BinaryKey) -> &mut Binary {
        self.binaries.entry(key).or_default()
    }

    fn set_stage(&mut self, key: BinaryKey, stage: Stage, cx: &mut Context<Self>) {
        self.entry(key).stage = stage;
        cx.notify();
    }

    // ---- Matching ----

    /// Match binary `key`'s functions, unless a run is under way or
    /// proposed already; `again` matches anew.
    pub fn start(&mut self, key: BinaryKey, again: bool, cx: &mut Context<Self>) {
        let busy = self.binaries.get(&key).is_some_and(|binary| !matches!(binary.stage, Stage::Idle | Stage::Failed(_)));
        if busy && !again {
            return;
        }
        let Some(target) = self.target(key, cx) else {
            return;
        };
        let Some(arch) = arch_of(&target.architecture) else {
            let message = format!("Dove names library functions in x64 and ARM64 code; this binary is {}.", target.architecture);
            self.set_stage(key, Stage::Failed(message.into()), cx);
            return;
        };
        let progress = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
        self.set_stage(key, Stage::Reading { done: 0, total: 0 }, cx);
        // The progress shows while the files are read.
        let shown = progress.clone();
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_EVERY).await;
                let (done, total) = (shown.0.load(Ordering::Relaxed), shown.1.load(Ordering::Relaxed));
                let reading = this.update(cx, |this, cx| {
                    let binary = this.entry(key);
                    let reading = matches!(binary.stage, Stage::Reading { .. });
                    if reading && binary.stage != (Stage::Reading { done, total }) {
                        binary.stage = Stage::Reading { done, total };
                        cx.notify();
                    }
                    reading
                });
                if !matches!(reading, Ok(true)) {
                    break;
                }
            }
        });
        let folder = Engine::global().folder().to_path_buf();
        let run = cx.spawn(async move |this, cx| {
            let counted = progress.clone();
            let built = cx
                .background_executor()
                .spawn(async move {
                    let toolchains = libsets::find(arch);
                    if toolchains.is_empty() {
                        return Ok(None);
                    }
                    let report = |done: usize, total: usize| {
                        counted.0.store(done, Ordering::Relaxed);
                        counted.1.store(total, Ordering::Relaxed);
                    };
                    libsets::build(&folder, &toolchains, &report).map(|built| Some((toolchains, built)))
                })
                .await;
            let stage = match built {
                Ok(None) if !cfg!(windows) => {
                    let _ = this.update(cx, |this, cx| this.set_stage(key, Stage::Matching, cx));
                    let executor = cx.background_executor().clone();
                    match matched(&target, &[], true, &executor).await {
                        Ok(None) => Stage::NoToolchain,
                        Ok(Some((checked, rows, _))) if rows.is_empty() => {
                            Stage::NoMatches { checked, description: model::description(None, false) }
                        }
                        Ok(Some((_, rows, saved))) => Stage::Proposal(Proposal::new(rows, &saved, &HashMap::new(), None)),
                        Err(message) => Stage::Failed(message),
                    }
                }
                Ok(None) => Stage::NoToolchain,
                Err(error) => Stage::Failed(format!("Dove could not read the library files: {error:#}").into()),
                Ok(Some((toolchains, built))) => {
                    let _ = this.update(cx, |this, cx| this.set_stage(key, Stage::Matching, cx));
                    let executor = cx.background_executor().clone();
                    let studio = toolchains
                        .iter()
                        .find(|toolchain| toolchain.source == Source::VisualStudio)
                        .map(|toolchain| toolchain.label.clone());
                    let sources: HashMap<String, Source> = built.sets.iter().map(|set| (set.name.clone(), set.source)).collect();
                    let searched =
                        model::description(studio.as_deref(), toolchains.iter().any(|toolchain| toolchain.source == Source::WindowsSdk));
                    match matched(&target, &built.sets.iter().map(|set| set.id.clone()).collect::<Vec<_>>(), false, &executor).await {
                        Ok(None) => Stage::NoMatches { checked: 0, description: searched },
                        Ok(Some((checked, rows, _))) if rows.is_empty() => Stage::NoMatches { checked, description: searched },
                        Ok(Some((_, rows, saved))) => Stage::Proposal(Proposal::new(rows, &saved, &sources, studio.as_deref())),
                        Err(message) => Stage::Failed(message),
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                let binary = this.entry(key);
                binary.stage = stage;
                binary.ticker = None;
                cx.notify();
            });
        });
        let binary = self.entry(key);
        binary.ticker = Some(ticker);
        binary.run = Some(run);
    }

    /// Put the proposal away; the document offers to match again.
    pub fn cancel(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let binary = self.entry(key);
        binary.run = None;
        binary.ticker = None;
        binary.stage = Stage::Idle;
        cx.notify();
    }

    pub fn toggle(&mut self, key: BinaryKey, address: u64, cx: &mut Context<Self>) {
        if let Stage::Proposal(proposal) = &mut self.entry(key).stage {
            proposal.toggle(address);
            cx.notify();
        }
    }

    /// Show every row ("N more").
    pub fn expand(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Stage::Proposal(proposal) = &mut self.entry(key).stage {
            proposal.expanded = true;
            cx.notify();
        }
    }

    /// Name the checked functions.
    pub fn name(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Stage::Proposal(proposal) = &self.entry(key).stage else {
            return;
        };
        let proposal = proposal.clone();
        let Some(target) = self.target(key, cx) else {
            return;
        };
        let batches = proposal.batches(&target.id);
        if batches.is_empty() {
            return;
        }
        self.set_stage(key, Stage::Naming(proposal.clone()), cx);
        let run = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let mut failure = None;
            let mut saved = Vec::new();
            for (set, batch) in batches {
                match call(&target.client, "annotate", batch, &executor).await.map(|reply| annotations_wire::parse_written(&reply)) {
                    Ok(Written::Applied(_)) => saved.push(set),
                    Ok(Written::Refused(message)) => failure = Some(SharedString::from(message)),
                    Err(message) => failure = Some(message),
                }
                if failure.is_some() {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                // After a failure the earlier libraries' batches are saved:
                // the heading counts them and Undo takes them back.
                let undo = proposal.undo(&saved);
                let stage = Stage::Named(Named {
                    count: undo.len(),
                    description: proposal.description.clone(),
                    undo,
                    undoing: false,
                    error: failure,
                });
                this.set_stage(key, stage, cx);
                this.changed(key, cx);
            });
        });
        self.entry(key).run = Some(run);
    }

    /// Take the names given back.
    pub fn undo(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Stage::Named(named) = &mut self.entry(key).stage else {
            return;
        };
        if named.undoing || named.undo.is_empty() {
            return;
        }
        named.undoing = true;
        let undo = named.undo.clone();
        let Some(target) = self.target(key, cx) else {
            return;
        };
        cx.notify();
        let run = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let written = call(&target.client, "annotate", model::undo_batch(&target.id, &undo), &executor)
                .await
                .map(|reply| annotations_wire::parse_written(&reply));
            let _ = this.update(cx, |this, cx| {
                match written {
                    Ok(Written::Applied(_)) => this.entry(key).stage = Stage::Idle,
                    Ok(Written::Refused(message)) => this.named_error(key, message.into()),
                    Err(message) => this.named_error(key, message),
                }
                cx.notify();
                this.changed(key, cx);
            });
        });
        self.entry(key).run = Some(run);
    }

    fn named_error(&mut self, key: BinaryKey, message: SharedString) {
        if let Stage::Named(named) = &mut self.entry(key).stage {
            named.undoing = false;
            named.error = Some(message);
        }
    }

    /// Saved names changed: what was learned, and the library names, are
    /// read again.
    fn changed(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        if let Some(session) = self.session.upgrade() {
            Learn::of(&session, cx).update(cx, |learn, cx| learn.refresh(key, cx));
        }
        self.read_names(key, cx);
    }

    /// Read which functions of binary `key` were named from a library.
    fn read_names(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(target) = self.target(key, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let Ok(names) = saved_names(&target, &executor).await else { return };
            let _ = this.update(cx, |this, cx| {
                this.entry(key).named = names
                    .into_iter()
                    .filter_map(|(address, name, author)| {
                        let library = model::library_of(author.as_deref())?;
                        Some((address, LibraryName { name: name.into(), library: libsig::library_label(library).to_owned().into() }))
                    })
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Names in and out ----

    /// Read the names file at `path` and show what it would change (a dry
    /// run); an IDA database's names are read from it first.
    pub fn import(&mut self, key: BinaryKey, path: PathBuf, cx: &mut Context<Self>) {
        let Some(target) = self.target(key, cx) else {
            return;
        };
        let file: SharedString = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        self.entry(key).io = Some(Io::Reading(file.clone()));
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let read = read_names_file(&target, &path, &executor).await;
            let io = match read {
                Err(detail) => Io::Failed { title: "The names could not be brought in".into(), detail },
                Ok((text, format)) => {
                    match call(&target.client, "interop_import", interop::import_arguments(&target.id, &text, format, true), &executor)
                        .await
                    {
                        Err(detail) => Io::Failed { title: "The names could not be brought in".into(), detail },
                        Ok(reply) => {
                            preview_io(Preview { file: file.clone(), text: Arc::new(text), format, imported: Imported::parse(&reply) })
                        }
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.entry(key).io = Some(io);
                cx.notify();
            });
        });
        self.entry(key).io_task = Some(task);
    }

    /// Write the names a preview showed.
    pub fn bring_in(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let Some(Io::Preview(preview)) = self.entry(key).io.clone() else {
            return;
        };
        let Some(target) = self.target(key, cx) else {
            return;
        };
        self.entry(key).io = Some(Io::Bringing(preview.clone()));
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let arguments = interop::import_arguments(&target.id, &preview.text, preview.format, false);
            let io = match call(&target.client, "interop_import", arguments, &executor).await {
                Err(detail) => Io::Failed { title: "The names could not be brought in".into(), detail },
                Ok(reply) => {
                    let imported = Imported::parse(&reply);
                    match imported.status {
                        ImportStatus::Applied | ImportStatus::Unchanged => {
                            Io::Done { title: brought_title(imported.writing()).into(), detail: format!("From {}.", preview.file).into() }
                        }
                        _ => Io::Failed { title: "The names could not be brought in".into(), detail: imported.message.into() },
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.entry(key).io = Some(io);
                cx.notify();
                this.changed(key, cx);
            });
        });
        self.entry(key).io_task = Some(task);
    }

    /// Back to the matches.
    pub fn dismiss_io(&mut self, key: BinaryKey, cx: &mut Context<Self>) {
        let binary = self.entry(key);
        binary.io = None;
        binary.io_task = None;
        cx.notify();
    }

    /// Write binary `key`'s saved names to `path` as `format`: the number
    /// of names written, or why not.
    pub fn export(
        &mut self,
        key: BinaryKey,
        format: ExportFormat,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize, SharedString>> {
        let Some(target) = self.target(key, cx) else {
            return Task::ready(Err("The binary isn't open.".into()));
        };
        cx.spawn(async move |_, cx| {
            let executor = cx.background_executor().clone();
            let (mut text, count) = exported(&target, format, &executor).await?;
            if format == ExportFormat::GhidraScript {
                text = interop::ghidra_script(&text, path.file_stem().and_then(|stem| stem.to_str()));
            }
            cx.background_executor()
                .spawn(async move { std::fs::write(&path, text) })
                .await
                .map_err(|error| SharedString::from(format!("The names weren't saved: {error}")))?;
            Ok(count)
        })
    }

    /// Load the debug info at `path` into binary `key`: what it says.
    pub fn load_debug_info(&mut self, key: BinaryKey, path: PathBuf, cx: &mut Context<Self>) -> Task<Result<SharedString, SharedString>> {
        let Some(target) = self.target(key, cx) else {
            return Task::ready(Err("The binary isn't open.".into()));
        };
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let inbox = Engine::global().inbox();
            let staged = cx
                .background_executor()
                .spawn(async move { stage::stage(&inbox, &path) })
                .await
                .map_err(|error| SharedString::from(format!("Dove could not read the file: {error}")))?;
            let arguments = interop::debug_info_arguments(&target.id, &staged.path().to_string_lossy());
            let reply = call(&target.client, "load_debug_info", arguments, &executor).await?;
            drop(staged);
            let said = match DebugInfo::parse(&reply) {
                DebugInfo::Loaded { partial, .. } if partial.is_empty() => Ok("Debug info loaded: its names and types show now.".into()),
                DebugInfo::Loaded { partial, .. } => Ok(format!("Debug info loaded, in part: {}.", partial.join("; ")).into()),
                DebugInfo::Refused(message) | DebugInfo::Failed(message) => Err(message.into()),
            };
            let _ = this.update(cx, |this, cx| this.changed(key, cx));
            said
        })
    }
}

/// The architecture of signature sets for a session's label ("x64").
fn arch_of(label: &str) -> Option<libsets::Arch> {
    match label {
        "x64" => Some(libsets::Arch::X86_64),
        "ARM64" => Some(libsets::Arch::Aarch64),
        _ => None,
    }
}

/// Call `tool` until it answers: while the engine prepares an index or is
/// busy the call is repeated. Every other reply is returned as it is, for
/// the typed readers (these tools answer `applied`, `dry_run`, `no_sets`,
/// `refused`…, which the views' shared loop takes for failures).
async fn call(client: &Client, tool: &str, arguments: Value, executor: &BackgroundExecutor) -> Result<Value, SharedString> {
    let mut wait = Duration::ZERO;
    loop {
        let reply = client.call(tool, arguments.clone()).await.map_err(|error| SharedString::from(session::call_message(&error)))?;
        if let Some(ReplyError::Other(message)) = reply_error(&reply) {
            return Err(message.into());
        }
        if !matches!(reply["status"].as_str(), Some("preparing" | "busy")) {
            return Ok(reply);
        }
        let after_ms = match settle(Ok(reply)) {
            Settled::Again { after_ms, .. } => after_ms,
            _ => PREPARING_RETRY_MS,
        };
        // A quick `preparing` answer backs off, to a second.
        wait = (wait * 2).max(Duration::from_millis(after_ms)).min(LONGEST_WAIT);
        executor.timer(wait).await;
    }
}

/// Match `sets` (and with `system` the engine's sets of this computer's
/// static libraries) against the binary, list the matched rows, clear the
/// run, and read the saved names: (function starts checked, rows, saved
/// names). `None`: no set fits the binary.
async fn matched(
    target: &Target,
    sets: &[String],
    system: bool,
    executor: &BackgroundExecutor,
) -> Result<Option<(usize, Vec<libsig::MatchRow>, HashMap<u64, String>)>, SharedString> {
    let reply = call(&target.client, "apply_signatures", libsig::apply_arguments(&target.id, sets, system), executor).await?;
    let checked = match Applied::parse(&reply) {
        Applied::Matched { counts, .. } => counts.candidates,
        Applied::NoSets => return Ok(None),
        Applied::Unsupported(message) | Applied::Failed(message) => return Err(message.into()),
    };
    let mut rows = Vec::new();
    let mut offset = 0;
    let listed = loop {
        let reply = match call(&target.client, "signature_matches", libsig::matches_arguments(&target.id, offset), executor).await {
            Ok(reply) => reply,
            Err(message) => break Err(message),
        };
        match MatchPage::parse(&reply) {
            Ok(page) => {
                rows.extend(page.rows);
                match page.next_offset.filter(|next| *next > offset) {
                    Some(next) => offset = next,
                    None => break Ok(()),
                }
            }
            Err(message) => break Err(message.into()),
        }
    };
    // Nothing shows a library name until you name the functions.
    let cleared = call(&target.client, "apply_signatures", libsig::clear_arguments(&target.id), executor).await;
    listed?;
    cleared?;
    let saved = saved_names(target, executor).await?.into_iter().map(|(address, name, _)| (address, name)).collect();
    Ok(Some((checked, rows, saved)))
}

/// The binary's saved function names, with their authors.
async fn saved_names(target: &Target, executor: &BackgroundExecutor) -> Result<Vec<(u64, String, Option<String>)>, SharedString> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let arguments = json!({
            "binary_id": target.id, "kind": annotations_wire::FUNCTION_NAME,
            "offset": offset, "limit": annotations_wire::PAGE, "detail": "full",
        });
        let reply = call(&target.client, "annotations", arguments, executor).await?;
        let page = annotations_wire::Page::parse(&reply).ok_or_else(|| SharedString::from("The saved names could not be read."))?;
        out.extend(model::saved_names(&page.entries));
        match page.next_offset.filter(|next| *next > offset) {
            Some(next) => offset = next,
            None => return Ok(out),
        }
    }
}

/// The text `interop_import` reads from the file at `path`, and its
/// format: the file itself (up to 4 MiB), or for an IDA database (`.i64`)
/// its names as CSV.
async fn read_names_file(
    target: &Target,
    path: &Path,
    executor: &BackgroundExecutor,
) -> Result<(String, Option<ImportFormat>), SharedString> {
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if extension == "i64" || extension == "idb" {
        let names = database_names(target, path, executor).await?;
        if names.is_empty() {
            return Err("The database names no address.".into());
        }
        return Ok((interop::names_csv(&names), Some(ImportFormat::Csv)));
    }
    let path = path.to_path_buf();
    let text = executor
        .spawn(async move {
            let size = std::fs::metadata(&path)?.len();
            if size > interop::MAX_IMPORT_BYTES {
                return Err(std::io::Error::other("the file is larger than 4 MB"));
            }
            std::fs::read_to_string(&path)
        })
        .await
        .map_err(|error| SharedString::from(format!("Dove could not read the file: {error}")))?;
    Ok((text, ImportFormat::of_extension(&extension)))
}

/// The names an IDA database states: imported into the engine (from a copy
/// in its inbox), then read page by page.
async fn database_names(target: &Target, path: &Path, executor: &BackgroundExecutor) -> Result<Vec<(u64, String)>, SharedString> {
    let inbox = Engine::global().inbox();
    let source = path.to_path_buf();
    let staged = executor
        .spawn(async move { stage::stage(&inbox, &source) })
        .await
        .map_err(|error| SharedString::from(format!("Dove could not read the file: {error}")))?;
    let reply = call(&target.client, "import_artifact", json!({ "path": staged.path().to_string_lossy() }), executor).await?;
    let Some(database) = reply["binary_id"].as_str().map(str::to_owned) else {
        return Err(dove_binary::wire::common::reply_message(&reply, "Dove could not read the database.").into());
    };
    let mut names = Vec::new();
    let mut offset = 0;
    loop {
        let reply: Value = call(&target.client, "i64_inspect", interop::i64_names_arguments(&database, offset), executor).await?;
        let (page, next) = interop::i64_names(&reply);
        names.extend(page);
        match next.filter(|next| *next > offset) {
            Some(next) => offset = next,
            None => return Ok(names),
        }
    }
}

/// Every page of an export joined: the text and the names in it.
async fn exported(target: &Target, format: ExportFormat, executor: &BackgroundExecutor) -> Result<(String, usize), SharedString> {
    let mut text = String::new();
    let mut entries = Vec::new();
    let mut count = 0;
    let mut offset = 0;
    let mut revision = None;
    loop {
        let tool = if format == ExportFormat::Json { "export_annotations" } else { "interop_export" };
        let reply = call(&target.client, tool, interop::export_arguments(&target.id, format, offset, revision), executor).await?;
        let next = if format == ExportFormat::Json {
            let (page, at, next) = interop::json_page(&reply)?;
            entries.extend(page);
            revision = revision.or(Some(at));
            next
        } else {
            let page = ExportPage::parse(&reply)?;
            text.push_str(&page.text);
            count = count.max(page.entries);
            revision = revision.or(Some(page.revision));
            page.next_offset
        };
        match next.filter(|next| *next > offset) {
            Some(next) => offset = next,
            None => break,
        }
    }
    if format == ExportFormat::Json {
        count = entries.len();
        text = interop::json_document(&target.id, revision.unwrap_or(0), entries);
    }
    Ok((text, count))
}

/// What a dry run shows: the preview, or why there is nothing to bring in.
fn preview_io(preview: Preview) -> Io {
    let imported = &preview.imported;
    match imported.status {
        ImportStatus::DryRun if imported.writing() > 0 => Io::Preview(preview),
        ImportStatus::DryRun | ImportStatus::Unchanged => Io::Done {
            title: "Nothing new to bring in".into(),
            detail: format!("Every name in {} is here already, or was left out.", preview.file).into(),
        },
        ImportStatus::Rejected => Io::Failed { title: "These names are another binary's".into(), detail: imported.message.clone().into() },
        _ => Io::Failed { title: "The names could not be brought in".into(), detail: imported.message.clone().into() },
    }
}

/// "12 names brought in".
pub fn brought_title(count: usize) -> String {
    match count {
        1 => "1 name brought in".to_owned(),
        count => format!("{count} names brought in"),
    }
}
