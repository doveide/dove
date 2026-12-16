//! A binary's Overview (frame A2): what is in the file. Six cards in rows
//! of two: the file's facts, how far the analysis got, its sections with
//! how random each one's bytes are, its imports by library, its resources
//! and its debug info (exports get a card of their own when there are
//! any). Facts and tables are read from the file; function counts are the
//! engine's inference, entropy is measured here (`wire::entropy`).
//!
//! The file-level states take the Overview's place or top ([`super::states`]):
//! a file Dove can't read as a program, a file that looks packed, and an
//! analysis that stopped at a limit.

mod cards;
mod imports;

use std::{
    collections::{HashMap, HashSet},
    io::Read as _,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use dove_binary::{
    Client, Engine,
    wire::{
        BinaryRef, entropy,
        overview::{self, Coverage, Pdb, Segment, Summary, SymbolPage, SymbolRow, SymbolSource},
        pe_resources::{self, ResourceFacts, language_tag},
        units::size_label,
    },
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    tooltip::{ManagedTooltipExt as _, Tooltip},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    references::ask::ask,
    states::{self, outline_button, packed, stopped, unreadable},
};
use crate::{
    ai::ids,
    binary::{
        analysis::{Analysis, Phase, duration_text},
        session::{BinaryKey, BinarySession, Load, Page, Place, SessionEvent, call_message},
    },
    settings::store::{self, Scope},
    theme::{Tokens, tokens},
};
use cards::{bar, card, fact_row, identity_label, kind_label, mono, sha_label, value};

/// Pages of imports or exports read at most (64 rows each).
const MOST_SYMBOL_PAGES: usize = 64;
/// Pages of segments read at most (64 each).
const MOST_SEGMENT_PAGES: usize = 16;
/// Width of a section's entropy bar and of a library's share bar.
const ENTROPY_BAR: f32 = 40.;
const LIBRARY_BAR: f32 = 60.;

/// What the Overview has read of its binary. A binary read again (the
/// engine restarted) starts over.
#[derive(Default)]
struct Data {
    summary: Option<Summary>,
    /// Why the file's facts are missing.
    summary_failed: Option<SharedString>,
    /// The file is not a program: what it seems to be (`None`: unknown).
    unreadable: Option<Option<&'static str>>,
    coverage: Option<Coverage>,
    strings: Option<u64>,
    imports: Vec<SymbolRow>,
    exports: Vec<SymbolRow>,
    resources: Option<ResourceFacts>,
    /// Bits per byte by segment index, as each is measured.
    entropy: HashMap<usize, f64>,
    entropy_done: bool,
    /// Callers of an import, by name.
    callers: HashMap<String, usize>,
    /// The import rows shown open.
    open: HashSet<String>,
    /// A call failed at a worker's limit: its message.
    stopped: Option<String>,
    tasks: Vec<Task<()>>,
}

pub struct OverviewView {
    session: Entity<BinarySession>,
    key: BinaryKey,
    analysis: Entity<Analysis>,
    data: Data,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

/// This computer's memory in bytes.
fn physical_memory() -> Option<u64> {
    static MEMORY: LazyLock<Option<u64>> = LazyLock::new(|| {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        Some(system.total_memory()).filter(|bytes| *bytes > 0)
    });
    *MEMORY
}

impl OverviewView {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let analysis = Analysis::of(&session, cx);
        let subscriptions = [
            cx.subscribe(&session, move |this, _, event: &SessionEvent, cx| match *event {
                // Read (again): the engine may have started over.
                SessionEvent::Ready(ready) if ready == key => {
                    this.data = Data::default();
                    this.load(cx);
                }
                _ => cx.notify(),
            }),
            cx.observe(&analysis, |_, _, cx| cx.notify()),
        ];
        let mut this = Self { session, key, analysis, data: Data::default(), scroll: ScrollHandle::new(), _subscriptions: subscriptions };
        this.load(cx);
        this
    }

    /// The connection and ID of the binary, once it is ready.
    fn binary(&self, cx: &App) -> Option<(Client, String)> {
        let binary = self.session.read(cx).get(self.key).filter(|binary| binary.is_ready())?;
        Some((binary.client.clone()?, binary.binary_id.clone()?))
    }

    /// Read the file's facts, coverage and string count; the rest follows
    /// the facts.
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            cx.notify();
            return;
        };
        let path = self.session.read(cx).get(self.key).map(|binary| binary.path.clone()).unwrap_or_default();
        let summary = cx.spawn({
            let (client, id) = (client.clone(), id.clone());
            async move |this, cx| {
                let mut summary: Option<Summary> = None;
                let mut offset = 0;
                for _ in 0..MOST_SEGMENT_PAGES {
                    let reply = call(&client, "inspect_artifact", overview::inspect_arguments(&id, offset), cx).await;
                    let reply = match reply {
                        Ok(reply) => reply,
                        Err(message) => {
                            let _ = this.update(cx, |this, cx| this.failed(Some(message), cx));
                            return;
                        }
                    };
                    if offset == 0 && unreadable::unreadable(&reply) {
                        let seems = cx.background_executor().spawn(async move { head(&path) }).await;
                        let _ = this.update(cx, |this, cx| {
                            this.data.unreadable =
                                Some(seems.and_then(|head| unreadable::seems_to_be(&path_name(&this.session, this.key, cx), &head)));
                            cx.notify();
                        });
                        return;
                    }
                    match Summary::parse(&reply) {
                        Ok(page) => {
                            let next = page.next_offset;
                            summary = Some(match summary.take() {
                                Some(first) => more_segments(first, page),
                                None => page,
                            });
                            match next {
                                Some(next) if next > offset => offset = next,
                                _ => break,
                            }
                        }
                        Err(message) => {
                            let _ = this.update(cx, |this, cx| {
                                this.data.summary_failed = Some(message.into());
                                cx.notify();
                            });
                            return;
                        }
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.data.summary = summary;
                    this.after_summary(cx);
                    cx.notify();
                });
            }
        });
        let coverage = cx.spawn({
            let (client, id) = (client.clone(), id.clone());
            async move |this, cx| {
                let reply =
                    ask(&this, cx, &client, "function_coverage", overview::coverage_arguments(&BinaryRef::Id(id)), |_, _, _| {}).await;
                let _ = this.update(cx, |this, cx| match reply {
                    Ok(reply) => {
                        this.data.coverage = Some(Coverage::parse(&reply));
                        cx.notify();
                    }
                    Err(message) => this.failed(Some(message.to_string()), cx),
                });
            }
        });
        let strings = cx.spawn(async move |this, cx| {
            let reply = ask(&this, cx, &client, "search_strings", json!({"binary_id": id, "limit": 1}), |_, _, _| {}).await;
            let _ = this.update(cx, |this, cx| match reply {
                Ok(reply) => {
                    this.data.strings = reply["total"].as_u64();
                    cx.notify();
                }
                Err(message) => this.failed(Some(message.to_string()), cx),
            });
        });
        self.data.tasks.extend([summary, coverage, strings]);
    }

    /// A part could not be read: a worker that hit its limit stops the
    /// analysis (state 7); anything else leaves that part out.
    fn failed(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        if let Some(message) = message.filter(|message| stopped::limit_of(message).is_some()) {
            self.data.stopped = Some(message);
        }
        cx.notify();
    }

    /// With the facts: measure the sections, read the imports, exports and
    /// resources.
    fn after_summary(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        let Some(summary) = self.data.summary.clone() else {
            return;
        };
        self.data.tasks.push(self.measure(client.clone(), id.clone(), summary.segments.clone(), cx));
        let source = summary.symbol_source();
        let image = summary.pe_image();
        for exports in [false, true] {
            self.data.tasks.push(self.read_symbols(client.clone(), id.clone(), source, image, exports, cx));
        }
        if source == SymbolSource::Pe {
            let target = self.resources_target(&id, cx);
            self.data.tasks.push(self.read_resources(client, target, cx));
        }
    }

    /// The entropy of each segment's file bytes, segment by segment.
    fn measure(&self, client: Client, id: String, segments: Vec<Segment>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            for (ix, segment) in segments.iter().enumerate() {
                let Some(offset) = segment.file_offset.filter(|_| segment.file_size > 0) else {
                    continue;
                };
                let mut counts = [0u64; 256];
                for (start, length) in entropy::sample_windows(offset, segment.file_size) {
                    match call(&client, "read_artifact_bytes", entropy::window_arguments(&id, start, length), cx).await {
                        Ok(reply) => match entropy::window_bytes(&reply) {
                            Ok(bytes) => entropy::tally(&mut counts, &bytes),
                            Err(_) => break,
                        },
                        Err(message) => {
                            let _ = this.update(cx, |this, cx| this.failed(Some(message), cx));
                            return;
                        }
                    }
                }
                let Some(bits) = entropy::shannon(&counts) else {
                    continue;
                };
                let alive = this.update(cx, |this, cx| {
                    this.data.entropy.insert(ix, bits);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.data.entropy_done = true;
                cx.notify();
            });
        })
    }

    /// Every page of the imports (with the delay-loaded ones) or exports.
    fn read_symbols(
        &self,
        client: Client,
        id: String,
        source: SymbolSource,
        image: Option<overview::PeImage>,
        exports: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut requests: Vec<(&'static str, Value)> = overview::symbol_request(source, &id, exports, 0).into_iter().collect();
            if source == SymbolSource::Pe && !exports {
                requests.push(("read_pe_delay_imports", json!({"binary_id": id, "offset": 0, "limit": overview::PE_PAGE})));
            }
            let mut rows = Vec::new();
            for (tool, first) in requests {
                let mut arguments = first;
                for _ in 0..MOST_SYMBOL_PAGES {
                    let reply = match ask(&this, cx, &client, tool, arguments.clone(), |_, _, _| {}).await {
                        Ok(reply) => reply,
                        Err(message) => {
                            let _ = this.update(cx, |this, cx| this.failed(Some(message.to_string()), cx));
                            break;
                        }
                    };
                    let page = match source {
                        SymbolSource::Pe => SymbolPage::parse_pe(&reply, exports, image),
                        _ => SymbolPage::parse_symbols(&reply),
                    };
                    let Ok(page) = page else {
                        break;
                    };
                    rows.extend(page.rows);
                    match page.next_offset {
                        Some(next) => arguments["offset"] = json!(next),
                        None => break,
                    }
                }
            }
            let _ = this.update(cx, |this, cx| {
                if exports {
                    this.data.exports = rows;
                } else {
                    this.data.imports = rows;
                }
                cx.notify();
            });
        })
    }

    /// Read the resources by the file's path when it is in the project, so
    /// the engine links the `.mui` beside it; else by its ID.
    fn resources_target(&self, id: &str, cx: &App) -> BinaryRef {
        let session = self.session.read(cx);
        let root = session.root(cx);
        match session.get(self.key).map(|binary| binary.path.clone()) {
            Some(path) if path.starts_with(&root) => BinaryRef::Path(path.to_string_lossy().into_owned()),
            _ => BinaryRef::Id(id.to_owned()),
        }
    }

    /// The resources of the file, then of the `.mui` it links.
    fn read_resources(&self, client: Client, target: BinaryRef, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let Some(mut facts) = read_all_resources(&this, cx, &client, target).await else {
                return;
            };
            let mui = facts.mui_to_read().map(|mui| mui.path.clone());
            if let Some(mui) = mui
                && let Some(language) = read_all_resources(&this, cx, &client, BinaryRef::Path(mui)).await
            {
                facts.merge_mui(&language);
            }
            let _ = this.update(cx, |this, cx| {
                this.data.resources = Some(facts);
                cx.notify();
            });
        })
    }

    /// Count the callers of the imports in `members` not counted yet.
    fn count_callers(&mut self, members: Vec<usize>, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        let names: Vec<String> = members
            .iter()
            .filter_map(|ix| self.data.imports.get(*ix))
            .map(|row| row.name.clone())
            .filter(|name| !self.data.callers.contains_key(name))
            .collect();
        let task = cx.spawn(async move |this, cx| {
            for name in names {
                let reply = call(&client, "callers", json!({"binary_id": id, "name": name, "limit": 1}), cx).await;
                let Ok(reply) = reply else {
                    continue;
                };
                let total = reply["total"].as_u64().unwrap_or(0) as usize;
                if this
                    .update(cx, |this, cx| {
                        this.data.callers.insert(name, total);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        self.data.tasks.push(task);
    }

    /// Go to `address` (a function's start when `function`), and show it
    /// as code, or as bytes when it is data.
    fn go(&mut self, address: u64, function: bool, name: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        let place = Place { function: function.then_some(address), address: Some(address), name };
        let key = self.key;
        self.session.update(cx, |session, cx| session.navigate(key, place, cx));
        if function {
            window.dispatch_action(Box::new(super::ShowCode), cx);
        } else {
            window.dispatch_action(Box::new(super::ShowBytes), cx);
        }
    }

    /// The file's bytes in the Code view's hex dump (a file the engine
    /// can't map has no addresses to show).
    fn show_file_bytes(&self, window: &mut Window, cx: &mut App) {
        let session = self.session.read(cx);
        let Some(path) = session.get(self.key).map(|binary| binary.path.clone()) else {
            return;
        };
        let Some(workspace) = session.workspace().upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            workspace.open_file(path.clone(), window, cx);
            if let Some(panel) = workspace.open_file_panel(&path, cx) {
                panel.update(cx, |panel, cx| panel.show_as_hex(window, cx));
            }
        });
    }

    /// Pick a PDB (or a DWARF file) and load its names and types.
    fn load_debug_info(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) = self.binary(cx) else {
            return;
        };
        let picked =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Load".into()) });
        let task = cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // The engine reads files under its import roots: one from
            // elsewhere goes through the inbox, as an opened binary does.
            let staged = match dove_binary::stage::stage(&Engine::global().inbox(), &path) {
                Ok(staged) => staged,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.note(format!("Dove could not copy {} for the engine: {error}", path.display()), true, cx)
                    });
                    return;
                }
            };
            let arguments = json!({"binary_id": id, "debug_path": staged.path().to_string_lossy(), "by": "user"});
            let reply = call(&client, "load_debug_info", arguments, cx).await;
            drop(staged);
            let _ = this.update(cx, |this, cx| match reply {
                Ok(reply) if matches!(reply["status"].as_str(), Some("applied" | "partial" | "unchanged")) => {
                    this.note(format!("Loaded the debug info in {}", path.display()), false, cx);
                    // Names and types changed: read everything again.
                    this.data = Data::default();
                    this.load(cx);
                }
                Ok(reply) => {
                    let message = dove_binary::wire::common::reply_message(&reply, "The debug info does not match this file.");
                    this.note(format!("{} was not loaded: {message}", path.display()), true, cx);
                }
                Err(message) => this.note(format!("{} was not loaded: {message}", path.display()), true, cx),
            });
        });
        self.data.tasks.push(task);
    }

    /// Add a folder to the symbol path: the engine starts again with it and
    /// finds the PDB there when it decompiles.
    fn add_symbol_folder(&mut self, cx: &mut Context<Self>) {
        let picked =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Add".into()) });
        let task = cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            cx.update(|cx| {
                let current = store::get::<String>(ids::BINARY_SYMBOL_PATH, None);
                let path = with_symbol_folder(&current, &folder);
                store::set(ids::BINARY_SYMBOL_PATH, &Scope::User, Some(json!(path)), cx);
            });
        });
        self.data.tasks.push(task);
    }

    /// Read the file again with a worker memory limit of `megabytes`: the
    /// setting changes, the engine starts again with it, every open binary
    /// is read again, and this one's analysis picks up where it stopped.
    fn retry_with(&mut self, megabytes: u64, cx: &mut Context<Self>) {
        store::set(ids::BINARY_WORKER_MEMORY, &Scope::User, Some(json!(megabytes)), cx);
        let key = self.key;
        let ready = self.session.update(cx, |session, _| session.when_ready(key));
        let analysis = self.analysis.clone();
        let task = cx.spawn(async move |_, cx| {
            if ready.await.is_ok() {
                analysis.update(cx, |analysis, cx| analysis.start(key, cx));
            }
        });
        self.data.stopped = None;
        self.data.tasks.push(task);
        cx.notify();
    }

    fn note(&mut self, text: String, error: bool, cx: &mut Context<Self>) {
        let level = if error { crate::binary::session::NoteLevel::Error } else { crate::binary::session::NoteLevel::Info };
        let key = self.key;
        self.session.update(cx, |session, cx| session.note(Some(key), level, text, cx));
    }
}

/// Call `tool` off the UI thread; a failure in the user's words.
async fn call(client: &Client, tool: &'static str, arguments: Value, cx: &mut AsyncApp) -> Result<Value, String> {
    let client = client.clone();
    cx.background_executor().spawn(async move { client.call(tool, arguments).await }).await.map_err(|error| call_message(&error))
}

/// Every page of `target`'s resources.
async fn read_all_resources(
    this: &WeakEntity<OverviewView>,
    cx: &mut AsyncApp,
    client: &Client,
    target: BinaryRef,
) -> Option<ResourceFacts> {
    let mut facts = ResourceFacts::default();
    let mut offset = 0;
    loop {
        let reply = ask(this, cx, client, "read_pe_resources", pe_resources::arguments(&target, offset), |_, _, _| {}).await.ok()?;
        facts.receive(&reply).ok()?;
        match facts.next_offset {
            Some(next) if next > offset => offset = next,
            _ => return Some(facts),
        }
    }
}

/// The first bytes of `path`.
fn head(path: &Path) -> Option<Vec<u8>> {
    let mut head = Vec::with_capacity(unreadable::HEAD_BYTES);
    std::fs::File::open(path).ok()?.take(unreadable::HEAD_BYTES as u64).read_to_end(&mut head).ok()?;
    Some(head)
}

fn path_name(session: &Entity<BinarySession>, key: BinaryKey, cx: &App) -> PathBuf {
    session.read(cx).get(key).map(|binary| PathBuf::from(binary.name.as_ref())).unwrap_or_default()
}

/// The summary read so far with a later page of its segments.
fn more_segments(first: Summary, page: Summary) -> Summary {
    let mut segments = first.segments;
    segments.extend(page.segments);
    Summary { segments, segments_total: page.segments_total.or(first.segments_total), next_offset: page.next_offset, ..first }
}

/// The symbol path with `folder` added (`;`-separated, as
/// `_NT_SYMBOL_PATH`); unchanged when it is there already.
fn with_symbol_folder(current: &str, folder: &Path) -> String {
    let folder = folder.to_string_lossy();
    let current = current.trim().trim_end_matches(';');
    if current.split(';').any(|entry| entry.trim().eq_ignore_ascii_case(&folder)) {
        current.to_owned()
    } else if current.is_empty() {
        folder.into_owned()
    } else {
        format!("{current};{folder}")
    }
}

/// `140001000`: an address as the sections table writes it.
fn bare_hex(address: u64) -> String {
    format!("{address:x}")
}

impl OverviewView {
    fn render_file(&self, summary: Option<&Summary>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let binary = self.session.read(cx).get(self.key);
        let facts = binary.and_then(|binary| binary.facts.clone());
        let sha = binary.and_then(|binary| binary.binary_id.clone());
        let mut card = card(IconName::Binary, "File", None, 2., t);
        if let Some(kind) = summary.and_then(|summary| kind_label(summary.role.as_deref(), summary.subsystem.as_deref())) {
            card = card.child(fact_row("Kind", value(kind, t.text), t));
        }
        if let Some(facts) = &facts {
            let magic = summary.and_then(|summary| summary.pe_magic.as_deref()).map(str::to_uppercase);
            card = card.child(fact_row(
                "Format",
                value(
                    match facts.architecture.is_empty() {
                        true => magic.unwrap_or_else(|| facts.format.to_string()),
                        false => format!("{} · {}", magic.unwrap_or_else(|| facts.format.to_string()), facts.architecture),
                    },
                    t.text,
                ),
                t,
            ));
        }
        if let Some(size) = summary.and_then(|summary| summary.file_size).or(facts.as_ref().and_then(|facts| facts.size)) {
            card = card.child(fact_row("Size", value(size_label(size), t.text), t));
        }
        if let Some(entry) = summary.and_then(|summary| summary.entry).or(facts.as_ref().and_then(|facts| facts.entry)) {
            card = card.child(fact_row(
                "Entry point",
                div()
                    .id("binary-overview-entry")
                    .cursor_pointer()
                    .child(mono(dove_binary::wire::hex(entry), t.link, t))
                    .on_click(cx.listener(move |this, _, window, cx| this.go(entry, true, None, window, cx))),
                t,
            ));
        }
        if let Some(base) = summary.and_then(|summary| summary.image_base).or(facts.as_ref().and_then(|facts| facts.image_base)) {
            card = card.child(fact_row("Image base", mono(dove_binary::wire::hex(base), t.text, t), t));
        }
        if let Some(sha) = sha {
            let full = SharedString::from(sha.clone());
            card = card.child(fact_row(
                "SHA-256",
                div()
                    .id("binary-overview-sha")
                    .child(mono(sha_label(&sha), t.text, t))
                    .managed_tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx)),
                t,
            ));
        }
        card
    }

    fn render_analysis(&self, summary: Option<&Summary>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let run = self.analysis.read(cx).run(self.key);
        let counts = run.and_then(|run| run.counts);
        let coverage = self.data.coverage.as_ref();
        let functions = counts.map(|counts| counts.candidates as u64).or(coverage.and_then(|coverage| coverage.functions));
        let detail = match (run.map(|run| &run.phase), counts) {
            (Some(Phase::Finished), _) => match run.and_then(|run| run.elapsed) {
                Some(elapsed) => format!("functions, decompiled in {}", duration_text(elapsed)),
                None => "functions, decompiled".to_owned(),
            },
            (Some(phase), Some(counts)) if phase.is_active() => {
                format!("functions, {} decompiled so far", stopped::thousands(counts.done() as u64))
            }
            (Some(_), Some(counts)) => format!("functions, {} decompiled", stopped::thousands(counts.done() as u64)),
            _ => "functions".to_owned(),
        };
        let mut card = card(IconName::Activity, "Analysis", None, 6., t);
        if let Some(functions) = functions {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .h(px(33.))
                    .gap(px(8.))
                    .pt(px(2.))
                    .pb(px(4.))
                    .child(
                        div()
                            .text_size(px(22.))
                            .line_height(px(27.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(stopped::thousands(functions)),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(detail)),
            );
        }
        if let Some(counts) = counts.filter(|counts| counts.candidates > 0) {
            let other = counts.unsupported + counts.failed;
            let parts = [(counts.complete, t.green), (counts.partial, t.yellow), (other, t.red), (counts.pending, t.veil(0x14))];
            card = card.child(div().flex().w_full().h(px(6.)).gap(px(2.)).children(parts.into_iter().filter(|(count, _)| *count > 0).map(
                |(count, color)| {
                    let mut part = div().h_full().min_w(px(6.)).flex_basis(px(0.)).rounded(px(3.)).bg(color);
                    part.style().flex_grow = Some(count as f32);
                    part
                },
            )));
            let legend = |dot: Hsla, label: String| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(div().size(px(6.)).rounded_full().bg(dot))
                    .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(label))
            };
            let reasons: Vec<String> = coverage.map(|coverage| coverage.partial_reasons.clone()).unwrap_or_default();
            let mut tip = String::from(
                "A partial function decompiled with gaps: code Dove couldn't follow, such as a jump through a table it couldn't read, stays as it is, and the C says where.",
            );
            for reason in reasons.iter().take(4) {
                tip.push_str("\n• ");
                tip.push_str(reason);
            }
            let tip = SharedString::from(tip);
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .h(px(14.))
                    .gap(px(14.))
                    .child(legend(t.green, format!("{} complete", stopped::thousands(counts.complete as u64))))
                    .when(counts.partial > 0, |this| {
                        this.child(legend(t.yellow, format!("{} partial", stopped::thousands(counts.partial as u64))))
                    })
                    .when(other > 0, |this| this.child(legend(t.red, format!("{} failed", stopped::thousands(other as u64)))))
                    .child(
                        div()
                            .id("binary-overview-partial")
                            .text_size(px(11.5))
                            .text_color(t.link)
                            .cursor_pointer()
                            .child("What partial means")
                            .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    ),
            );
        }
        if let Some(strings) = self.data.strings {
            card = card.child(fact_row("Strings", value(stopped::thousands(strings), t.text), t));
        }
        if let Some(named) = coverage.and_then(|coverage| coverage.named_functions) {
            let pdb_loaded = summary.and_then(|summary| summary.pdb.as_ref()).is_some_and(|pdb| pdb.state == "loaded");
            let from = match (summary.map(Summary::symbol_source), pdb_loaded) {
                (_, true) => "from debug info, imports and exports",
                (Some(SymbolSource::Pe), false) => "from imports and exports",
                _ => "from symbols, imports and exports",
            };
            card = card.child(fact_row("Named", value(format!("{} {from}", stopped::thousands(named)), t.text), t));
        }
        let session = self.session.clone();
        let key = self.key;
        card.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pt(px(4.))
                .child(outline_button("binary-overview-libraries", None, "Name library functions", t).on_click(move |_, _, cx| {
                    session.update(cx, |session, cx| session.navigate_page(key, Page::new("libraries"), cx));
                }))
                .child(
                    outline_button("binary-overview-load-debug", None, "Load debug info…", t)
                        .on_click(cx.listener(|this, _, _, cx| this.load_debug_info(cx))),
                ),
        )
    }

    fn render_sections(&self, summary: &Summary, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let count = summary.segments_total.unwrap_or(summary.segments.len()).to_string();
        let head = |text: &'static str, width: Option<f32>, right: bool| {
            div()
                .flex()
                .when_some(width, |this, width| this.flex_none().w(px(width)))
                .when(width.is_none(), |this| this.flex_1().min_w_0())
                .when(right, |this| this.justify_end())
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text_faint)
                .child(text)
        };
        let thead = div()
            .flex()
            .items_center()
            .w_full()
            .h(px(20.))
            .gap(px(8.))
            .px(px(6.))
            .child(head("NAME", Some(56.), false))
            .child(head("ADDRESS", Some(80.), false))
            .child(head("SIZE", Some(52.), true))
            .child(head("", Some(30.), false))
            .child(head("ENTROPY", None, false));
        let rows = summary.segments.iter().enumerate().map(|(ix, segment)| {
            let address = segment.address;
            let bits = self.data.entropy.get(&ix).copied();
            let hover = t.veil(0x0a);
            let tip = SharedString::from(format!(
                "{} bytes in memory, {} in the file{}",
                segment.memory_size,
                segment.file_size,
                segment.file_offset.map(|offset| format!(" at offset 0x{offset:x}")).unwrap_or_default()
            ));
            div()
                .id(("binary-overview-section", ix))
                .flex()
                .items_center()
                .w_full()
                .h(px(22.))
                .gap(px(8.))
                .px(px(6.))
                .rounded(px(5.))
                .when(address.is_some(), |this| this.cursor_pointer().hover(move |style| style.bg(hover)))
                .child(
                    div()
                        .flex_none()
                        .w(px(56.))
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(segment.name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(80.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(address.map(bare_hex).unwrap_or_default()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_end()
                        .w(px(52.))
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(size_label(segment.memory_size)),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(30.))
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(segment.permissions()),
                )
                .child(div().flex().flex_1().min_w_0().items_center().gap(px(6.)).when_some(bits, |this, bits| {
                    this.child(bar(ENTROPY_BAR, bits / 8., t.text_muted, t))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("{bits:.1}")))
                }))
                .managed_tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(address) = address {
                        this.go(address, false, None, window, cx);
                    }
                }))
        });
        card(IconName::Boxes, "Sections", Some(count), 2., t).child(thead).children(rows)
    }

    fn render_imports(&self, summary: &Summary, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let rows = &self.data.imports;
        if rows.is_empty() {
            return None;
        }
        let groups = imports::groups(rows);
        let pe = summary.symbol_source() == SymbolSource::Pe;
        let most = groups.iter().map(|group| group.members.len()).max().unwrap_or(1).max(1);
        let mut card = card(IconName::Import, "Imports", Some(imports::head_label(rows.len(), &groups, pe)), 2., t);
        for (gx, group) in groups.iter().enumerate() {
            let open = self.data.open.contains(&group.name);
            let toggled = group.name.clone();
            let members = group.members.clone();
            let hover = t.veil(0x0a);
            card = card.child(
                div()
                    .id(("binary-overview-library", gx))
                    .flex()
                    .items_center()
                    .w_full()
                    .h(px(22.))
                    .gap(px(8.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(
                        div().flex().flex_none().w(px(10.)).justify_center().child(
                            Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(px(if open { 11.2 } else { 9.6 }))
                                .text_color(t.text_muted),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.5))
                            .text_color(t.text)
                            .child(imports::row_label(group)),
                    )
                    .child(bar(LIBRARY_BAR, group.members.len() as f64 / most as f64, t.text_muted, t))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_end()
                            .w(px(30.))
                            .text_size(px(11.5))
                            .text_color(t.text_secondary)
                            .child(group.members.len().to_string()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.data.open.remove(&toggled) {
                            this.data.open.insert(toggled.clone());
                            this.count_callers(members.clone(), cx);
                        }
                        cx.notify();
                    })),
            );
            if open {
                let functions = group.members.iter().filter_map(|ix| rows.get(*ix).map(|row| (*ix, row))).map(|(ix, row)| {
                    let callers = self.data.callers.get(&row.name).copied().filter(|count| *count > 0);
                    let (address, name) = (row.address, SharedString::from(row.name.clone()));
                    div()
                        .id(("binary-overview-import", ix))
                        .flex()
                        .items_center()
                        .h(px(18.))
                        .gap(px(6.))
                        .when(address.is_some(), |this| this.cursor_pointer())
                        .child(div().font_family(t.mono_font.clone()).text_size(px(11.5)).text_color(t.syntax.function).child(name.clone()))
                        .when_some(callers, |this, callers| {
                            this.child(div().text_size(px(11.)).text_color(t.text_faint).child(match callers {
                                1 => "1 caller".to_owned(),
                                n => format!("{n} callers"),
                            }))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(address) = address {
                                this.go(address, false, Some(name.clone()), window, cx);
                            }
                        }))
                });
                card = card.child(div().flex().flex_col().w_full().pl(px(26.)).pb(px(2.)).children(functions));
            }
        }
        Some(card)
    }

    fn render_exports(&self, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let rows = &self.data.exports;
        if rows.is_empty() {
            return None;
        }
        let items = rows.iter().enumerate().map(|(ix, row)| {
            let (address, code, name) = (row.address, row.is_code(), SharedString::from(row.name.clone()));
            let hover = t.veil(0x0a);
            div()
                .id(("binary-overview-export", ix))
                .flex()
                .items_center()
                .w_full()
                .h(px(22.))
                .gap(px(8.))
                .px(px(6.))
                .rounded(px(5.))
                .when(address.is_some(), |this| this.cursor_pointer().hover(move |style| style.bg(hover)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.syntax.function)
                        .child(name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(11.5))
                        .text_color(t.text_secondary)
                        .child(address.map(bare_hex).or(row.detail.clone()).unwrap_or_default()),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(address) = address {
                        this.go(address, code, Some(name.clone()), window, cx);
                    }
                }))
        });
        Some(card(IconName::Package, "Exports", Some(rows.len().to_string()), 2., t).children(items))
    }

    fn render_resources(&self, t: &Tokens, cx: &App) -> Option<Div> {
        let facts = self.data.resources.as_ref()?;
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.to_string()).unwrap_or_default();
        let mui_name = format!("{name}.mui");
        let linked = facts.mui_to_read().is_some();
        let elsewhere = || value(format!("in {mui_name}"), t.text_muted);
        let mut rows: Vec<Div> = Vec::new();
        if let Some(version) = facts.version_label() {
            rows.push(fact_row("Version", value(version, t.text), t));
        }
        if facts.strings > 0 {
            rows.push(fact_row(
                "Strings",
                value(
                    format!(
                        "{} in {} {}",
                        stopped::thousands(facts.strings as u64),
                        facts.string_tables,
                        if facts.string_tables == 1 { "table" } else { "tables" }
                    ),
                    t.text,
                ),
                t,
            ));
        } else if facts.strings_in_mui() && !linked {
            rows.push(fact_row("Strings", elsewhere(), t));
        }
        if !facts.dialogs.is_empty() {
            let titles = facts.dialog_titles();
            let text = if titles.is_empty() { facts.dialogs.len().to_string() } else { format!("{} · {titles}", facts.dialogs.len()) };
            rows.push(fact_row("Dialogs", value(text, t.text), t));
        } else if facts.dialogs_in_mui() && !linked {
            rows.push(fact_row("Dialogs", elsewhere(), t));
        }
        if facts.menus > 0 {
            rows.push(fact_row("Menus", value(facts.menus.to_string(), t.text), t));
        } else if facts.menus_in_mui() && !linked {
            rows.push(fact_row("Menus", elsewhere(), t));
        }
        if facts.icons > 0 {
            rows.push(fact_row("Icons", value(facts.icons.to_string(), t.text), t));
        }
        let language = match (facts.mui_to_read(), facts.language_neutral) {
            (Some(mui), _) => Some(value(
                match &mui.language {
                    Some(language) => format!("{language} · {mui_name}"),
                    None => mui_name.clone(),
                },
                t.text,
            )),
            (None, true) => Some(value(format!("{mui_name} not here"), t.text_muted)),
            (None, false) if !facts.languages.is_empty() => {
                Some(value(facts.languages.iter().map(|id| language_tag(*id)).collect::<Vec<_>>().join(", "), t.text))
            }
            _ => None,
        };
        if let Some(language) = language {
            rows.push(fact_row("Language", language, t));
        }
        (!rows.is_empty()).then(|| card(IconName::Package, "Resources", None, 2., t).children(rows))
    }

    fn render_debug_info(&self, pdb: &Pdb, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let loaded = pdb.state == "loaded";
        let note: Option<String> = match pdb.state.as_str() {
            "loaded" => None,
            "not_found" => {
                Some("Not on this computer. Load it to get the original function names and types. Dove never downloads symbols.".into())
            }
            "found_mismatched" => Some(
                "The PDB found here is from another build. Load the one that matches to get the original function names and types.".into(),
            ),
            _ => pdb.message.clone().or_else(|| Some(pdb.label())),
        };
        card(IconName::FingerprintPattern, "Debug info", None, 4., t)
            .when_some(pdb.path.clone(), |this, path| this.child(fact_row("PDB name", mono(path, t.text, t), t)))
            .when_some(pdb.guid.clone(), |this, guid| {
                this.child(fact_row("Matches", mono(identity_label(&guid, pdb.age), t.text_secondary, t), t))
            })
            .when_some(note, |this, note| {
                this.child(div().w_full().text_size(px(11.5)).line_height(px(17.)).text_color(t.text_muted).child(note))
            })
            .when(!loaded, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pt(px(2.))
                        .child(
                            outline_button("binary-overview-load-pdb", None, "Load a PDB…", t)
                                .on_click(cx.listener(|this, _, _, cx| this.load_debug_info(cx))),
                        )
                        .child(
                            outline_button("binary-overview-symbol-folder", None, "Add a symbol folder…", t)
                                .on_click(cx.listener(|this, _, _, cx| this.add_symbol_folder(cx))),
                        ),
                )
            })
    }

    /// The stopped state, when a worker hit its limit reading this file:
    /// the analysis's own failure, or one of the Overview's reads.
    fn render_stopped(&self, message: &str, kept: Option<usize>, t: &Tokens, cx: &mut Context<Self>) -> Option<Div> {
        let limit = stopped::limit_of(message)?;
        let name = self.session.read(cx).get(self.key).map(|binary| binary.name.to_string()).unwrap_or_default();
        let physical = physical_memory();
        let current = stopped::worker_limit(
            store::get::<u64>(ids::BINARY_WORKER_MEMORY, None),
            Engine::global().config().workers.map(|workers| workers as u64),
            physical,
        );
        let retry = (limit == stopped::Limit::Memory).then(|| stopped::retry_limit_mb(current, physical)).flatten();
        let view = cx.entity().downgrade();
        let retry = retry.map(|megabytes| {
            let view = view.clone();
            let retry: Box<dyn Fn(&ClickEvent, &mut Window, &mut App)> = Box::new(move |_, _, cx| {
                let _ = view.update(cx, |this, cx| this.retry_with(megabytes, cx));
            });
            (megabytes, retry)
        });
        let ready = self.binary(cx).is_some();
        let entry = self.data.summary.as_ref().and_then(|summary| summary.entry);
        let show_bytes = cx.listener(move |this, _, window, cx| match entry.filter(|_| ready) {
            Some(entry) => this.go(entry, false, None, window, cx),
            None => this.show_file_bytes(window, cx),
        });
        Some(stopped::render(stopped::reason_line(&name, limit, current), retry, show_bytes, kept, t))
    }

    /// The packed state, once the code is measured and counted.
    fn render_packed(&self, summary: &Summary, t: &Tokens) -> Option<Div> {
        let functions = self.data.coverage.as_ref()?.functions?;
        let sections: Vec<entropy::SectionEntropy> = summary
            .segments
            .iter()
            .enumerate()
            .map(|(ix, segment)| entropy::SectionEntropy {
                name: segment.name.clone(),
                executable: segment.executable,
                file_size: if segment.file_offset.is_some() { segment.file_size } else { 0 },
                entropy: self.data.entropy.get(&ix).copied(),
            })
            .collect();
        let packed = entropy::looks_packed(&sections, functions)?;
        let entry = summary.entry;
        let session = self.session.clone();
        let key = self.key;
        let emulate = {
            let session = session.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                if let Some(entry) = entry {
                    super::emulate::run_entry_until_new_code(&session, key, entry, window, cx);
                }
            }
        };
        let debug = move |_: &ClickEvent, window: &mut Window, cx: &mut App| super::debug::start(&session, key, window, cx);
        Some(packed::render(&packed, &size_label(packed.code_bytes), t, emulate, debug))
    }
}

/// Two cards side by side; a missing one leaves its half empty.
fn row(left: Option<Div>, right: Option<Div>) -> Option<Div> {
    if left.is_none() && right.is_none() {
        return None;
    }
    Some(
        div()
            .flex()
            .items_start()
            .w_full()
            .gap(px(16.))
            .child(left.unwrap_or_else(|| div().flex_1()))
            .child(right.unwrap_or_else(|| div().flex_1())),
    )
}

impl Render for OverviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(binary) = self.session.read(cx).get(self.key) else {
            return div().into_any_element();
        };
        let (name, load) = (binary.name.to_string(), binary.load.clone());
        match &load {
            Load::Failed(message) => {
                return match self.render_stopped(message, None, &t, cx) {
                    Some(state) => states::centred("binary-overview-state", state).into_any_element(),
                    None => super::binary_state("binary-overview-state", &self.session, &t, cx)
                        .map(IntoElement::into_any_element)
                        .unwrap_or_else(|| div().into_any_element()),
                };
            }
            Load::Opening => {
                return super::binary_state("binary-overview-state", &self.session, &t, cx)
                    .map(IntoElement::into_any_element)
                    .unwrap_or_else(|| div().into_any_element());
            }
            Load::Ready => {}
        }
        if let Some(seems) = self.data.unreadable {
            let view = cx.entity().downgrade();
            let show_bytes = cx.listener(|this, _, window, cx| this.show_file_bytes(window, cx));
            let close = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| {
                    let key = this.key;
                    this.session.update(cx, |session, cx| session.close(key, cx));
                });
            };
            return states::centred("binary-overview-state", unreadable::render(&name, seems, &t, show_bytes, close)).into_any_element();
        }
        let summary = self.data.summary.clone();
        let run = self.analysis.read(cx).run(self.key);
        // What stays: the functions decompiled before it stopped, else the
        // functions the index found (a sweep that failed early has none).
        let kept = run
            .and_then(|run| run.counts)
            .map(|counts| counts.done())
            .filter(|done| *done > 0)
            .or_else(|| self.data.coverage.as_ref().and_then(|coverage| coverage.functions).map(|functions| functions as usize));
        let analysis_failure = match run.map(|run| &run.phase) {
            Some(Phase::Failed(message)) => Some(message.clone()),
            _ => None,
        };
        let stopped_message = analysis_failure.filter(|message| stopped::limit_of(message).is_some()).or(self.data.stopped.clone());
        let top = match &stopped_message {
            Some(message) => self.render_stopped(message, kept, &t, cx),
            None => summary.as_ref().and_then(|summary| self.render_packed(summary, &t)),
        };
        let file = self.render_file(summary.as_ref(), &t, cx);
        let analysis = self.render_analysis(summary.as_ref(), &t, cx);
        let sections = summary.as_ref().map(|summary| self.render_sections(summary, &t, cx));
        let imports = summary.as_ref().and_then(|summary| self.render_imports(summary, &t, cx));
        let resources = self.render_resources(&t, cx);
        // A file that names no PDB (no CodeView record) has no debug info to
        // tell of.
        let debug = summary
            .as_ref()
            .and_then(|summary| summary.pdb.clone())
            .filter(|pdb| pdb.path.is_some())
            .map(|pdb| self.render_debug_info(&pdb, &t, cx));
        let exports = self.render_exports(&t, cx);
        let failed = self.data.summary_failed.clone();
        div()
            .id("binary-overview")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .pt(px(18.))
                    .px(px(24.))
                    .pb(px(18.))
                    .gap(px(16.))
                    .children(top)
                    .when_some(failed, |this, failed| this.child(div().text_size(px(12.)).text_color(t.error_text).child(failed)))
                    .children(row(Some(file), Some(analysis)))
                    .children(row(sections, imports))
                    .children(row(resources, debug))
                    .children(row(exports, None)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_symbol_folder_is_added_once() {
        let folder = Path::new(r"C:\symbols");
        assert_eq!(with_symbol_folder("", folder), r"C:\symbols");
        assert_eq!(with_symbol_folder(r"srv*C:\cache*https://example.com;", folder), r"srv*C:\cache*https://example.com;C:\symbols");
        assert_eq!(with_symbol_folder(r"c:\SYMBOLS", folder), r"c:\SYMBOLS");
    }
}
