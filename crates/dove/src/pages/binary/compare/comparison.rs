//! One comparison of two builds, shared by its document and the sidebar:
//! which file is older, what `diff_binaries` paired, and the function
//! selected with what the two builds' C and code say of it.
//!
//! One build is a binary open in the session (the document's); the other
//! is a file (Compare with…) or the snapshot the engine kept of a file
//! that changed on disk. Of two files the one modified earlier is older; a
//! snapshot is always the older.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use dove_binary::{
    Client,
    stage::Staged,
    wire::{
        self, BinaryRef, Preparing,
        decompile::{Decompilation, Decompile, Step},
        diff::{Counts, DiffRequest, Function, Listing, Pair, PairDetail, Side, View},
        instructions::{Instruction, InstructionPage, InstructionsAt},
    },
};
use gpui_kit::*;
use serde_json::json;

use super::model::{self, Cell, Row};
use crate::{
    binary::{
        changed::{all_rows, new_reference},
        session::{BinaryKey, BinarySession, call_message},
    },
    pages::binary::code::fetch,
};

/// What the model is asked when a pair is shown.
const SUMMARY_SYSTEM: &str = "You explain how one function changed between two builds of a program, from its decompiled C in each. Answer with one or two plain sentences: what the newer build does differently, then what that changes for someone using the program. Call the builds by the names given. Name functions as the C names them. No code, no lists, no quotes around the answer.";
/// C sent to the model per side.
const SUMMARY_LIMIT: usize = 12_000;
/// Instructions shown of one added block.
const MAX_BLOCK_INSTRUCTIONS: usize = 24;
/// How far past its base an image's addresses can be (4 GiB: a PE's
/// limit; addresses past it are numbers).
const IMAGE_SPAN: u64 = 1 << 32;

/// The build the session hasn't open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Other {
    /// A file: Compare with…
    File(PathBuf),
    /// The engine's snapshot of the file as Dove first read it (its
    /// binary ID): the file changed on disk.
    Snapshot(String),
}

impl Other {
    /// The document key that names it.
    pub fn key(&self) -> SharedString {
        match self {
            Other::File(path) => format!("file:{}", path.display()).into(),
            Other::Snapshot(id) => format!("snapshot:{id}").into(),
        }
    }

    pub fn parse(key: &str) -> Option<Other> {
        if let Some(path) = key.strip_prefix("file:") {
            return Some(Other::File(PathBuf::from(path)));
        }
        key.strip_prefix("snapshot:").filter(|id| wire::common::valid_binary_id(id)).map(|id| Other::Snapshot(id.to_owned()))
    }
}

/// One of the two builds.
#[derive(Default)]
pub struct Build {
    /// Its file name.
    pub name: SharedString,
    /// What tells it from the other ("2410").
    pub label: String,
    pub path: Option<PathBuf>,
    /// Its key, when it is the session's binary.
    pub key: Option<BinaryKey>,
    pub id: Option<String>,
    /// Where its addresses lie.
    pub image: Range<u64>,
    /// The inbox copy of a file outside the project, kept while compared.
    _staged: Option<Staged>,
}

impl Build {
    fn reference(&self) -> Option<BinaryRef> {
        self.id.clone().map(BinaryRef::Id)
    }
}

/// Where the comparison stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Load {
    /// Reading the builds, or the engine pairing their functions.
    Opening(Option<Preparing>),
    Failed(SharedString),
    Ready,
}

/// The sidebar's lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Changed,
    Added,
    Removed,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Changed, Kind::Added, Kind::Removed];
}

/// The selected function, as both builds have it.
#[derive(Default)]
pub struct Shown {
    pub detail: Option<PairDetail>,
    pub old_c: Option<Decompilation>,
    pub new_c: Option<Decompilation>,
    /// The two columns.
    pub rows: Vec<Row>,
    /// The instructions of the added (or removed) lines, and the build
    /// they are read from.
    pub instructions: Vec<Instruction>,
    pub instructions_new: bool,
    /// The model's account of the change.
    pub summary: Option<String>,
    pub loading: bool,
    pub failed: Option<SharedString>,
}

pub struct Comparison {
    session: Entity<BinarySession>,
    /// The document's binary.
    pub key: BinaryKey,
    pub other: Other,
    client: Option<Client>,
    pub old: Build,
    pub new: Build,
    pub load: Load,
    pub counts: Option<Counts>,
    /// How long the engine took to pair the functions.
    pub elapsed: Duration,
    pub changed: Vec<Pair>,
    pub identical: Vec<Pair>,
    pub added: Vec<Function>,
    pub removed: Vec<Function>,
    /// Saved names: (new build?, function start) → name.
    names: HashMap<(bool, u64), String>,
    pub selected: Option<(Kind, usize)>,
    pub folded: HashSet<Kind>,
    /// Inline instead of side by side.
    pub inline: bool,
    pub shown: Shown,
    /// The model's answers, per pair (old start, new start).
    summaries: HashMap<(u64, u64), String>,
    _load: Option<Task<()>>,
    _shown: Option<Task<()>>,
    _summary: Option<Task<()>>,
}

impl Comparison {
    pub fn new(session: Entity<BinarySession>, key: BinaryKey, other: Other, cx: &mut Context<Self>) -> Comparison {
        let mut this = Comparison {
            session,
            key,
            other,
            client: None,
            old: Build::default(),
            new: Build::default(),
            load: Load::Opening(None),
            counts: None,
            elapsed: Duration::ZERO,
            changed: Vec::new(),
            identical: Vec::new(),
            added: Vec::new(),
            removed: Vec::new(),
            names: HashMap::new(),
            selected: None,
            folded: HashSet::new(),
            inline: false,
            shown: Shown::default(),
            summaries: HashMap::new(),
            _load: None,
            _shown: None,
            _summary: None,
        };
        this.start(cx);
        this
    }

    pub fn session(&self) -> &Entity<BinarySession> {
        &self.session
    }

    /// The rows a kind lists.
    pub fn count(&self, kind: Kind) -> usize {
        match kind {
            Kind::Changed => self.changed.len(),
            Kind::Added => self.added.len(),
            Kind::Removed => self.removed.len(),
        }
    }

    /// A function's name: the one saved for it, the file's, or
    /// `sub_<address>`.
    pub fn name(&self, new: bool, function: &Function) -> String {
        self.names.get(&(new, function.address)).cloned().unwrap_or_else(|| function.title())
    }

    /// The selected row's functions: (old, new).
    pub fn selection(&self) -> Option<(Option<&Function>, Option<&Function>)> {
        let (kind, index) = self.selected?;
        Some(match kind {
            Kind::Changed => {
                let pair = self.changed.get(index)?;
                (Some(&pair.old), Some(&pair.new))
            }
            Kind::Added => (None, Some(self.added.get(index)?)),
            Kind::Removed => (Some(self.removed.get(index)?), None),
        })
    }

    pub fn selected_pair(&self) -> Option<&Pair> {
        match self.selected? {
            (Kind::Changed, index) => self.changed.get(index),
            _ => None,
        }
    }

    /// The selected function's name, as the newer build has it (the older
    /// for a removed one); the C's name before `sub_`.
    pub fn selected_name(&self) -> Option<String> {
        let (old, new) = self.selection()?;
        let saved =
            |new_side: bool, function: &Function| self.names.get(&(new_side, function.address)).cloned().or_else(|| function.name.clone());
        let decompiled = |c: &Option<Decompilation>| c.as_ref().and_then(|c| c.annotated_name.clone().or_else(|| c.name.clone()));
        match (old, new) {
            (_, Some(new)) => Some(saved(true, new).or_else(|| decompiled(&self.shown.new_c)).unwrap_or_else(|| new.title())),
            (Some(old), None) => Some(saved(false, old).or_else(|| decompiled(&self.shown.old_c)).unwrap_or_else(|| old.title())),
            (None, None) => None,
        }
    }

    /// The function the newer build calls that the older doesn't, to open:
    /// the first one the C can name.
    pub fn new_callee(&self) -> Option<String> {
        let detail = self.shown.detail.as_ref()?;
        detail.calls.added.iter().find_map(|item| {
            let rest = item.strip_prefix("new function ")?;
            let address = rest.split_whitespace().next()?;
            Some(format!("sub_{}", address.strip_prefix("0x")?))
        })
    }

    pub fn toggle_fold(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if !self.folded.remove(&kind) {
            self.folded.insert(kind);
        }
        cx.notify();
    }

    pub fn set_inline(&mut self, inline: bool, cx: &mut Context<Self>) {
        if self.inline != inline {
            self.inline = inline;
            cx.notify();
        }
    }

    /// Read both builds and pair their functions.
    fn start(&mut self, cx: &mut Context<Self>) {
        self.load = Load::Opening(None);
        let session = self.session.clone();
        let (key, other) = (self.key, self.other.clone());
        let ready = session.update(cx, |session, _| session.when_ready(key));
        let executor = cx.background_executor().clone();
        self._load = Some(cx.spawn(async move |this, cx| {
            let opened = match ready.await {
                Ok(()) => session
                    .read_with(cx, |session, cx| {
                        let binary = session.get(key)?;
                        let base = binary.facts.as_ref().and_then(|facts| facts.image_base).unwrap_or(0);
                        Some((
                            binary.client.clone()?,
                            binary.binary_id.clone()?,
                            binary.path.clone(),
                            binary.name.clone(),
                            session.root(cx),
                            base,
                        ))
                    })
                    .ok_or_else(|| SharedString::from("the binary was closed")),
                Err(message) => Err(message),
            };
            let result = match opened {
                Ok((client, id, path, name, root, base)) => {
                    read(&client, key, id, path, name, root, base, other, &executor, &this, cx).await
                }
                Err(message) => Err(message),
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(read) => this.took(read, cx),
                    Err(message) => this.load = Load::Failed(message),
                }
                cx.notify();
            });
        }));
    }

    fn took(&mut self, read: Read, cx: &mut Context<Self>) {
        self.client = Some(read.client);
        self.old = read.old;
        self.new = read.new;
        self.counts = Some(read.counts);
        self.elapsed = read.elapsed;
        self.changed = read.changed;
        self.identical = read.identical;
        self.added = read.added;
        self.removed = read.removed;
        self.names = read.names;
        self.load = Load::Ready;
        let first = Kind::ALL.into_iter().find(|kind| self.count(*kind) > 0);
        if let Some(kind) = first {
            self.select(kind, 0, cx);
        }
    }

    /// Show the `index`th function of `kind`.
    pub fn select(&mut self, kind: Kind, index: usize, cx: &mut Context<Self>) {
        if self.selected == Some((kind, index)) || index >= self.count(kind) {
            return;
        }
        self.selected = Some((kind, index));
        self.shown = Shown { loading: true, ..Shown::default() };
        let Some(client) = self.client.clone() else {
            return;
        };
        let (old_ref, new_ref) = (self.old.reference(), self.new.reference());
        let (Some(old_ref), Some(new_ref)) = (old_ref, new_ref) else {
            return;
        };
        let (old, new) = match self.selection() {
            Some((old, new)) => (old.cloned(), new.cloned()),
            None => return,
        };
        let maps = (self.pair_map(false), self.pair_map(true));
        let images = (self.old.image.clone(), self.new.image.clone());
        let executor = cx.background_executor().clone();
        self._summary = None;
        self._shown = Some(cx.spawn(async move |this, cx| {
            let shown = show(&client, old_ref, new_ref, old, new, maps, images, &executor).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected != Some((kind, index)) {
                    return;
                }
                this.shown = shown;
                this.explain(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Each matched function's start on one side → its pair's number.
    fn pair_map(&self, new: bool) -> HashMap<u64, usize> {
        self.changed
            .iter()
            .chain(&self.identical)
            .enumerate()
            .map(|(at, pair)| (if new { pair.new.address } else { pair.old.address }, at))
            .collect()
    }

    /// Ask the model what the change of the shown pair does.
    fn explain(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.selected_pair() else {
            return;
        };
        let id = (pair.old.address, pair.new.address);
        if let Some(summary) = self.summaries.get(&id) {
            self.shown.summary = Some(summary.clone());
            return;
        }
        let (Some(old_c), Some(new_c)) = (&self.shown.old_c, &self.shown.new_c) else {
            return;
        };
        let text = |c: &Decompilation| -> String {
            let mut text: String = c.lines.iter().map(|line| format!("{}\n", line.copy_text())).collect();
            if text.len() > SUMMARY_LIMIT {
                let mut end = SUMMARY_LIMIT;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            text
        };
        let prompt = format!(
            "The older build is {old}, the newer {new}.\n\nC of the function in {old}:\n{}\nC of the function in {new}:\n{}",
            text(old_c),
            text(new_c),
            old = self.old.label,
            new = self.new.label,
        );
        let task = cx
            .background_executor()
            .spawn(async move { dove_agents::native::complete(crate::pages::changes::ai::ROLE, SUMMARY_SYSTEM, &prompt) });
        self._summary = Some(cx.spawn(async move |this, cx| {
            let Ok(answer) = task.await else {
                return;
            };
            let answer = wire::text::document(answer.trim().trim_matches('"'));
            let _ = this.update(cx, |this, cx| {
                this.summaries.insert(id, answer.clone());
                if this.selected_pair().is_some_and(|pair| (pair.old.address, pair.new.address) == id) {
                    this.shown.summary = Some(answer);
                    cx.notify();
                }
            });
        }));
    }
}

/// What reading the builds found.
struct Read {
    client: Client,
    old: Build,
    new: Build,
    counts: Counts,
    elapsed: Duration,
    changed: Vec<Pair>,
    identical: Vec<Pair>,
    added: Vec<Function>,
    removed: Vec<Function>,
    names: HashMap<(bool, u64), String>,
}

fn file_name(path: &Path) -> SharedString {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into()
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Import the other build, order the two, and pair their functions.
#[allow(clippy::too_many_arguments)]
async fn read(
    client: &Client,
    key: BinaryKey,
    id: String,
    path: PathBuf,
    name: SharedString,
    root: PathBuf,
    base: u64,
    other: Other,
    executor: &BackgroundExecutor,
    this: &WeakEntity<Comparison>,
    cx: &mut AsyncApp,
) -> Result<Read, SharedString> {
    let ours = Build {
        name,
        path: Some(path.clone()),
        key: Some(key),
        id: Some(id),
        image: base..base.saturating_add(IMAGE_SPAN),
        ..Build::default()
    };
    let (mut old, mut new) = match other {
        Other::Snapshot(snapshot) => {
            let old =
                Build { name: ours.name.clone(), path: None, key: None, id: Some(snapshot), image: ours.image.clone(), ..Build::default() };
            (old, ours)
        }
        Other::File(other_path) => {
            let (reference, staged) = new_reference(&other_path, &root)?;
            let mut arguments = json!({});
            reference.insert(&mut arguments);
            let reply = client.call("import_artifact", arguments).await.map_err(|error| SharedString::from(call_message(&error)))?;
            let other_id = reply["binary_id"]
                .as_str()
                .filter(|id| wire::common::valid_binary_id(id))
                .ok_or_else(|| SharedString::from(wire::common::reply_message(&reply, "Dove could not read the other build.")))?
                .to_owned();
            let other_base = wire::parse_address(&reply["observed"]["image_base"]).unwrap_or(0);
            let theirs = Build {
                name: file_name(&other_path),
                path: Some(other_path.clone()),
                key: None,
                id: Some(other_id),
                image: other_base..other_base.saturating_add(IMAGE_SPAN),
                _staged: staged,
                ..Build::default()
            };
            match modified(&other_path) > modified(&path) {
                true => (ours, theirs),
                false => (theirs, ours),
            }
        }
    };
    let (old_label, new_label) = match (&old.path, &new.path) {
        (Some(old_path), Some(new_path)) => model::build_labels(old_path, new_path),
        _ => model::build_labels(&path, &path),
    };
    (old.label, new.label) = (old_label, new_label);
    let (Some(old_ref), Some(new_ref)) = (old.reference(), new.reference()) else {
        return Err("Dove could not read the builds.".into());
    };

    let started = Instant::now();
    let summary = DiffRequest::new(old_ref.clone(), new_ref.clone(), View::Summary);
    let reply = fetch::call(client, "diff_binaries", summary.arguments(), executor, |preparing| {
        let _ = this.update(cx, |this, cx| {
            this.load = Load::Opening(preparing);
            cx.notify();
        });
    })
    .await;
    let reply = reply?;
    let elapsed = started.elapsed();
    let listing = Listing::<Pair>::parse(&reply);
    if let Some(message) = listing.message {
        return Err(message.into());
    }
    let counts = listing.counts.ok_or_else(|| SharedString::from("The comparison has no counts."))?;
    let full = |view| DiffRequest { full: true, ..DiffRequest::new(old_ref.clone(), new_ref.clone(), view) };
    let changed = all_rows::<Pair>(client, full(View::Changed), executor).await?;
    let identical = all_rows::<Pair>(client, full(View::Identical), executor).await?;
    let added = all_rows::<Function>(client, full(View::Added), executor).await?;
    let removed = all_rows::<Function>(client, full(View::Removed), executor).await?;
    let mut names = HashMap::new();
    for (new_side, build) in [(false, &old), (true, &new)] {
        if let Some(id) = &build.id {
            for (address, name) in saved_names(client, id).await {
                names.insert((new_side, address), name);
            }
        }
    }
    Ok(Read { client: client.clone(), old, new, counts, elapsed, changed, identical, added, removed, names })
}

/// The function names saved on a build (its annotations): none when they
/// can't be read, as the files' own names then stand.
async fn saved_names(client: &Client, id: &str) -> Vec<(u64, String)> {
    let mut names = Vec::new();
    let mut offset = 0;
    for _ in 0..64 {
        let arguments =
            json!({"binary_id": id, "kind": wire::annotations::FUNCTION_NAME, "offset": offset, "limit": 256, "detail": "full"});
        let Ok(reply) = client.call("annotations", arguments).await else {
            break;
        };
        let Some(page) = wire::annotations::Page::parse(&reply) else {
            break;
        };
        for entry in page.entries {
            if let (Some(address), Some(name)) = (wire::annotations::key_address(&entry.key), entry.text()) {
                names.push((address, wire::text::label(name)));
            }
        }
        match page.next_offset.filter(|next| *next > offset) {
            Some(next) => offset = next,
            None => break,
        }
    }
    names
}

/// A function's whole C.
async fn decompile(client: &Client, binary: BinaryRef, address: u64, executor: &BackgroundExecutor) -> Result<Decompilation, SharedString> {
    let mut request = Decompile::new(binary, address);
    let mut whole: Option<Decompilation> = None;
    loop {
        let step = request.read(client.call("decompile", request.arguments()).await);
        match step {
            Step::Page(page) => {
                let next = request.next_page(&page);
                match whole.as_mut() {
                    Some(whole) => whole.append(*page).map_err(SharedString::from)?,
                    None => whole = Some(*page),
                }
                match next {
                    Some(next) => request = next,
                    None => return whole.ok_or_else(|| SharedString::from("The function has no C.")),
                }
            }
            Step::Again { after_ms, .. } => executor.timer(Duration::from_millis(after_ms.max(50))).await,
            Step::Failed(message) => return Err(message.into()),
        }
    }
}

/// The instructions of `blocks` (start, count) of a build.
async fn instructions(client: &Client, id: &str, blocks: Vec<(u64, usize)>) -> Vec<Instruction> {
    let mut out = Vec::new();
    for (address, count) in blocks {
        let request = InstructionsAt { binary_id: id.to_owned(), address, count: count.min(MAX_BLOCK_INSTRUCTIONS) };
        if let Ok(reply) = client.call("instructions_at", request.arguments()).await {
            out.extend(InstructionPage::parse(&reply).instructions);
        }
    }
    out
}

/// The addresses the lines of one column cite that only this build has.
fn changed_addresses(c: &Decompilation, rows: &[Row], new: bool) -> Vec<u64> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Line { old: Cell::Changed(line), .. } if !new => Some(*line),
            Row::Line { new: Cell::Changed(line), .. } if new => Some(*line),
            _ => None,
        })
        .filter_map(|line| c.lines.get(line))
        .flat_map(|line| line.cited().into_iter().map(|span| span.address).collect::<Vec<_>>())
        .collect()
}

/// Read what the two builds say of the selected function.
#[allow(clippy::too_many_arguments)]
async fn show(
    client: &Client,
    old_ref: BinaryRef,
    new_ref: BinaryRef,
    old: Option<Function>,
    new: Option<Function>,
    (old_map, new_map): (HashMap<u64, usize>, HashMap<u64, usize>),
    (old_image, new_image): (Range<u64>, Range<u64>),
    executor: &BackgroundExecutor,
) -> Shown {
    let mut shown = Shown::default();
    if let Some(function) = &old {
        match decompile(client, old_ref.clone(), function.address, executor).await {
            Ok(c) => shown.old_c = Some(c),
            Err(message) => shown.failed = Some(message),
        }
    }
    if let Some(function) = &new {
        match decompile(client, new_ref.clone(), function.address, executor).await {
            Ok(c) => shown.new_c = Some(c),
            Err(message) => shown.failed = Some(message),
        }
    }
    if let (Some(old), Some(_)) = (&old, &new) {
        let request = DiffRequest::pair(old_ref.clone(), new_ref.clone(), Side::Old, old.address);
        match fetch::call(client, "diff_binaries", request.arguments(), executor, |_| {}).await {
            Ok(reply) => shown.detail = Some(PairDetail::parse(&reply)),
            Err(message) => shown.failed = Some(message),
        }
    }
    let lines = |c: &Option<Decompilation>, image: &Range<u64>, map: &HashMap<u64, usize>| -> Vec<String> {
        c.as_ref().map(|c| c.lines.iter().map(|line| model::normalise(&line.text, image, map)).collect()).unwrap_or_default()
    };
    let old_lines = lines(&shown.old_c, &old_image, &old_map);
    let new_lines = lines(&shown.new_c, &new_image, &new_map);
    shown.rows = model::rows(&model::line_diff(&old_lines, &new_lines));

    // The added lines' instructions: the new build's added or changed
    // blocks they cite (every added block when none is cited); the removed
    // lines', from the old build, when the new build has no line of its own.
    let id = |reference: &BinaryRef| match reference {
        BinaryRef::Id(id) => id.clone(),
        BinaryRef::Path(path) => path.clone(),
    };
    // Blocks of `own` and `similar` the lines cite, or else all of `own`.
    let pick = |own: &[wire::diff::Block], similar: Vec<wire::diff::Block>, cited: &[u64]| -> Vec<(u64, usize)> {
        let covering: Vec<(u64, usize)> = own
            .iter()
            .chain(&similar)
            .filter(|block| cited.iter().any(|address| (block.address..=block.last_instruction).contains(address)))
            .map(|block| (block.address, block.instructions))
            .collect();
        match covering.is_empty() {
            true => own.iter().map(|block| (block.address, block.instructions)).collect(),
            false => covering,
        }
    };
    let new_cited = shown.new_c.as_ref().map(|c| changed_addresses(c, &shown.rows, true)).unwrap_or_default();
    let (blocks, new_side) = match (&shown.detail, &shown.old_c) {
        (Some(detail), _) if !new_cited.is_empty() || detail.blocks.added > 0 => {
            let similar = detail.blocks.changed_blocks.iter().map(|(_, new)| *new).collect();
            (pick(&detail.blocks.added_blocks, similar, &new_cited), true)
        }
        (Some(detail), Some(old_c)) => {
            let similar = detail.blocks.changed_blocks.iter().map(|(old, _)| *old).collect();
            (pick(&detail.blocks.removed_blocks, similar, &changed_addresses(old_c, &shown.rows, false)), false)
        }
        // A function one build alone has: its first block's worth.
        (None, _) if shown.new_c.is_some() => (new.iter().map(|function| (function.address, MAX_BLOCK_INSTRUCTIONS)).collect(), true),
        (None, Some(_)) => (old.iter().map(|function| (function.address, MAX_BLOCK_INSTRUCTIONS)).collect(), false),
        _ => (Vec::new(), true),
    };
    let reference = if new_side { &new_ref } else { &old_ref };
    shown.instructions = instructions(client, &id(reference), blocks).await;
    shown.instructions_new = new_side;
    shown
}
