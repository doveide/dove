//! A user's flows on disk, under the agent directory (the `flock` CLI reads
//! them too):
//!
//! ```text
//! <agent_dir>/flows/index.json        project → flow, the default
//! <agent_dir>/flows/<id>.dove-flow    one flow (FlowFile JSON)
//! <agent_dir>/flows/trash/<id>.dove-flow   deleted, kept 30 days
//! ```
//!
//! Every write is a temporary file renamed into place, so a crash leaves the
//! old file or the new one, never half of one. Flow files of an older format
//! are migrated when read ([`crate::parse`]) and written back in this
//! build's format on the next save; the index keeps fields a newer dove
//! wrote, so writing it never drops them.
//!
//! The built-in flow ([`BUILTIN_ID`]) and "No flow" ([`OFF_ID`]) have no
//! files: they can be chosen for a project or as the default like any flow
//! (the caller builds them with [`crate::default_flow`] / [`crate::off_flow`]),
//! but never saved, listed or loaded.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::{
    BUILTIN_ID, EXTENSION, LoadError, OFF_ID, Severity,
    model::{Flow, FlowId, NodeId, NodeKind},
};

/// `flows/index.json`'s `format`.
pub const INDEX_FORMAT: &str = "dove-flow-index";
pub const INDEX_VERSION: u32 = 1;
/// How long a deleted flow stays in `flows/trash`.
pub const TRASH_DAYS: u64 = 30;

const INDEX_FILE: &str = "index.json";
const TRASH_DIR: &str = "trash";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    pub format: String,
    pub version: u32,
    /// For projects without a mapping ("Other projects"); `None`: the built-in.
    #[serde(default)]
    pub default: Option<FlowId>,
    /// [`project_key`] → flow.
    #[serde(default)]
    pub projects: BTreeMap<String, FlowId>,
}

impl Default for Index {
    fn default() -> Self {
        Self { format: INDEX_FORMAT.to_owned(), version: INDEX_VERSION, default: None, projects: BTreeMap::new() }
    }
}

impl Index {
    /// The flow used by projects without their own override (`BUILTIN_ID` when
    /// `self.default` is `None`).
    pub fn effective_default(&self) -> FlowId {
        self.default.clone().unwrap_or_else(|| FlowId::new(BUILTIN_ID))
    }

    /// The flow new tasks in `project_key` start on: its own override, else
    /// the global default, else `BUILTIN_ID`.
    pub fn effective_for(&self, project_key: Option<&str>) -> FlowId {
        project_key.and_then(|key| self.projects.get(key)).or(self.default.as_ref()).cloned().unwrap_or_else(|| FlowId::new(BUILTIN_ID))
    }

    /// The explicit override for `project_key`, if one is set.
    pub fn project_override(&self, project_key: &str) -> Option<&FlowId> {
        self.projects.get(project_key)
    }
}

/// One saved flow as the Advanced card lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowSummary {
    pub id: FlowId,
    pub name: String,
    /// The flow's own summary, else one made from its graph ([`describe`]).
    pub summary: String,
    /// Agent nodes, swarms' included.
    pub agents: usize,
    pub swarms: usize,
    pub budget: Option<f64>,
    pub rev: u32,
    pub path: PathBuf,
    /// Structural errors (the card says "2 problems").
    pub errors: usize,
    /// Why the file doesn't open (made by a newer dove, damaged, not a flow
    /// file, unreadable); `None` for a flow that loads. Such an entry has
    /// the file's id and path, the `name` (and `rev`) the file holds when its
    /// JSON reads, else the file name, and nothing else: the card shows
    /// "Couldn't open · …" with Reveal file and Delete (both work by its id).
    pub unavailable: Option<LoadError>,
}

/// Why a flow resolved for a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappedBy {
    Project,
    Default,
    /// Nothing mapped: the built-in flow.
    Builtin,
}

/// Where the flow a run ran is now ([`FlowStore::locate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whereabouts {
    /// One of your flows.
    User,
    /// The open project's flow file that has it.
    Project(PathBuf),
    /// Deleted since: from your flows (`project: false`) or the project's.
    Deleted { project: bool },
    /// Never saved (a new flow tried before its first save).
    Unsaved,
}

pub struct FlowStore {
    dir: PathBuf,
}

impl FlowStore {
    /// `agent_dir/flows` (created on the first save).
    pub fn open(agent_dir: &Path) -> Self {
        Self { dir: agent_dir.join("flows") }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of flow `id` (whether or not it exists); `None` for the
    /// built-in and for ids that can't name a file.
    pub fn path(&self, id: &FlowId) -> Option<PathBuf> {
        file_id(id).then(|| self.dir.join(format!("{id}.{EXTENSION}")))
    }

    /// Every saved flow, by name, including files that don't open (see
    /// [`FlowSummary::unavailable`]), so a flow never silently disappears.
    pub fn list(&self) -> Vec<FlowSummary> {
        let mut flows: Vec<FlowSummary> = self
            .files()
            .into_iter()
            .map(|(id, path, flow)| match flow {
                Ok(flow) => summarize(&flow, path),
                Err(error) => unavailable(id, path, error),
            })
            .collect();
        flows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
        flows
    }

    /// Every flow file that loads, with its path.
    fn flows(&self) -> Vec<(Flow, PathBuf)> {
        self.files().into_iter().filter_map(|(_, path, flow)| Some((flow.ok()?, path))).collect()
    }

    /// Every `<id>.dove-flow` file, loaded or why not.
    fn files(&self) -> Vec<(FlowId, PathBuf, Result<Flow, LoadError>)> {
        let Ok(entries) = fs::read_dir(&self.dir) else { return Vec::new() };
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == EXTENSION))
            .filter_map(|path| {
                let id = FlowId::new(path.file_stem()?.to_str()?);
                if !file_id(&id) {
                    return None;
                }
                let flow = self.load(&id);
                Some((id, path, flow))
            })
            .collect()
    }

    /// The flow `id`. Its file name is its id, whatever the file says.
    pub fn load(&self, id: &FlowId) -> Result<Flow, LoadError> {
        let path = self.path(id).ok_or_else(|| LoadError::Io(not_a_file(id)))?;
        let mut flow = read_flow(&path)?;
        flow.id = id.clone();
        Ok(flow)
    }

    /// Bumps `rev`, writes atomically. A flow without an id gets a new one
    /// (prefer [`FlowStore::create`] for new flows); the built-in can't be saved.
    pub fn save(&self, flow: &mut Flow) -> io::Result<()> {
        if flow.id.as_str().is_empty() {
            flow.id = new_id();
        }
        let path = self.path(&flow.id).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, not_a_file(&flow.id)))?;
        flow.rev = flow.rev.wrapping_add(1);
        let written = write_atomic(&path, crate::to_json(flow).as_bytes());
        if written.is_err() {
            flow.rev = flow.rev.wrapping_sub(1);
        } else {
            // Its Versions: a copy of every save that changed something.
            let _ = crate::saves::record(&self.saves_dir(&flow.id), flow, None, crate::saves::now_ms());
        }
        written
    }

    /// Where the saves of flow `id` are kept ([`crate::saves`]).
    pub fn saves_dir(&self, id: &FlowId) -> PathBuf {
        crate::saves::user_dir(self.dir.parent().unwrap_or(&self.dir), id.as_str())
    }

    /// A new flow from `flow` (a template, a copy): a new id, rev 1, its name
    /// made unique among the saved flows (" (2)", " (3)"…), saved.
    pub fn create(&self, mut flow: Flow) -> io::Result<Flow> {
        flow.id = new_id();
        flow.rev = 0;
        flow.name = self.free_name(&flow.name);
        self.save(&mut flow)?;
        Ok(flow)
    }

    /// A flow edited before its first save (a new flow, one brought back
    /// from a run), saved under the id it has, so the runs it made unsaved
    /// stay its own; a new id when it has none or one that's taken. Its name
    /// is made unique among the saved flows.
    pub fn save_new(&self, mut flow: Flow) -> io::Result<Flow> {
        if self.path(&flow.id).is_none_or(|path| path.exists()) {
            flow.id = new_id();
        }
        flow.name = self.free_name(&flow.name);
        self.save(&mut flow)?;
        Ok(flow)
    }

    /// Where flow `id` is now, for a run of it (Open flow): one of yours, a
    /// file of the project at `root` (by the id it holds, so a renamed file
    /// is found), deleted from either (the trash or its Versions remember
    /// it), or never saved.
    pub fn locate(&self, root: Option<&Path>, id: &FlowId) -> Whereabouts {
        let Some(path) = self.path(id) else { return Whereabouts::Unsaved };
        if path.is_file() {
            return Whereabouts::User;
        }
        if let Some(path) = root.and_then(|root| crate::project::find(root, id)) {
            return Whereabouts::Project(path);
        }
        let trashed = path.file_name().is_some_and(|name| self.dir.join(TRASH_DIR).join(name).is_file());
        if trashed || crate::saves::newest(&self.saves_dir(id)).is_some() {
            return Whereabouts::Deleted { project: false };
        }
        if root.is_some_and(|root| crate::project::was_here(root, id)) {
            return Whereabouts::Deleted { project: true };
        }
        Whereabouts::Unsaved
    }

    /// Moves it to the trash and drops every mapping to it. Flows deleted
    /// more than [`TRASH_DAYS`] ago leave the trash.
    pub fn delete(&self, id: &FlowId) -> io::Result<()> {
        let path = self.path(id).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, not_a_file(id)))?;
        let trash = self.dir.join(TRASH_DIR);
        if path.exists() {
            fs::create_dir_all(&trash)?;
            let target = trash.join(path.file_name().expect("a flow file has a name"));
            fs::rename(&path, &target)?;
            // The trash keeps it from now: its age counts from the delete.
            fs::OpenOptions::new().write(true).open(&target)?.set_modified(SystemTime::now())?;
        }
        self.update_index(|index| {
            let mut changed = false;
            if index.default.as_ref() == Some(id) {
                index.default = None;
                changed = true;
            }
            let before = index.projects.len();
            index.projects.retain(|_, flow| flow != id);
            changed || index.projects.len() != before
        })?;
        self.purge_trash(SystemTime::now());
        Ok(())
    }

    /// Undoes [`FlowStore::delete`]: the flow comes back from the trash (its
    /// project mappings don't).
    pub fn restore(&self, id: &FlowId) -> Result<Flow, LoadError> {
        let path = self.path(id).ok_or_else(|| LoadError::Io(not_a_file(id)))?;
        let trashed = self.dir.join(TRASH_DIR).join(path.file_name().expect("a flow file has a name"));
        fs::rename(&trashed, &path).map_err(|error| LoadError::Io(error.to_string()))?;
        self.load(id)
    }

    /// Empties the trash of flows deleted before `now - TRASH_DAYS`.
    pub fn purge_trash(&self, now: SystemTime) {
        let Ok(entries) = fs::read_dir(self.dir.join(TRASH_DIR)) else { return };
        let keep = Duration::from_secs(TRASH_DAYS * 24 * 60 * 60);
        for entry in entries.filter_map(Result::ok) {
            let deleted = entry.metadata().and_then(|meta| meta.modified());
            if deleted.is_ok_and(|deleted| now.duration_since(deleted).is_ok_and(|age| age > keep)) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// A `.dove-flow` file as a new flow: a new id, " (2)" on a name clash.
    pub fn import(&self, path: &Path) -> Result<Flow, LoadError> {
        let flow = read_flow(path)?;
        self.create(flow).map_err(|error| LoadError::Io(error.to_string()))
    }

    /// Writes flow `id` to `path` (atomically, in this build's format). A
    /// file that doesn't open here is copied as it is, so it can still be
    /// saved elsewhere (or opened by a newer dove).
    pub fn export(&self, id: &FlowId, path: &Path) -> Result<(), LoadError> {
        let bytes = match self.load(id) {
            Ok(flow) => crate::to_json(&flow).into_bytes(),
            Err(error @ LoadError::Io(_)) => return Err(error),
            Err(_) => {
                let source = self.path(id).ok_or_else(|| LoadError::Io(not_a_file(id)))?;
                fs::read(&source).map_err(|error| LoadError::Io(error.to_string()))?
            }
        };
        write_atomic(path, &bytes).map_err(|error| LoadError::Io(error.to_string()))
    }

    /// The index; an empty one when missing or unreadable.
    pub fn index(&self) -> Index {
        self.read_index().and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default()
    }

    pub fn set_project(&self, project_key: &str, flow: Option<&FlowId>) -> io::Result<()> {
        self.update_index(|index| {
            let before = index.projects.get(project_key).cloned();
            match flow {
                Some(flow) => index.projects.insert(project_key.to_owned(), flow.clone()),
                None => index.projects.remove(project_key),
            };
            index.projects.get(project_key) != before.as_ref()
        })
    }

    pub fn set_default(&self, flow: Option<&FlowId>) -> io::Result<()> {
        self.update_index(|index| {
            let changed = index.default.as_ref() != flow;
            index.default = flow.cloned();
            changed
        })
    }

    /// Sets the flow new tasks in `project_key` start on. When `flow` matches
    /// the global default, clears the project override so it follows future
    /// global changes cleanly instead of leaving a stale pin behind.
    pub fn set_project_default(&self, project_key: &str, flow: &FlowId) -> io::Result<()> {
        if flow.as_str().trim().is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "flow id cannot be empty"));
        }
        if flow.as_str().starts_with(crate::project::PREFIX) && crate::project::referenced(flow).is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid project flow reference"));
        }
        self.update_index(|index| {
            let matches_global = index.effective_default() == *flow;
            let before = index.projects.get(project_key).cloned();
            if matches_global {
                index.projects.remove(project_key);
            } else {
                index.projects.insert(project_key.to_owned(), flow.clone());
            }
            index.projects.get(project_key) != before.as_ref()
        })
    }

    /// Sets the global default flow for every project without its own override
    /// (`BUILTIN_ID` clears `index.default`). Refuses empty ids and
    /// project-scoped (`project:<slug>`) references. When `clear_project` is
    /// given, also removes that project's override so it immediately follows
    /// the new global default while preserving other projects' overrides.
    pub fn set_global_default(&self, flow: &FlowId, clear_project: Option<&str>) -> io::Result<()> {
        if flow.as_str().trim().is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "flow id cannot be empty"));
        }
        if flow.as_str().starts_with(crate::project::PREFIX) || crate::project::referenced(flow).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a project's own flow (.dove/flows) can only be the default for that project",
            ));
        }
        let next = (flow.as_str() != BUILTIN_ID).then(|| flow.clone());
        self.update_index(|index| {
            let mut changed = index.default != next;
            index.default = next;
            if let Some(key) = clear_project {
                changed |= index.projects.remove(key).is_some();
            }
            changed
        })
    }

    /// The flow for a session in `cwd`: its project's, else the default,
    /// else none (the built-in). A mapping may name [`BUILTIN_ID`] or
    /// [`OFF_ID`].
    pub fn resolve(&self, cwd: &Path) -> (Option<FlowId>, MappedBy) {
        let index = self.index();
        if let Some(flow) = index.projects.get(&project_key(cwd)) {
            return (Some(flow.clone()), MappedBy::Project);
        }
        match index.default {
            Some(flow) => (Some(flow), MappedBy::Default),
            None => (None, MappedBy::Builtin),
        }
    }

    /// `name`, or `name (2)`, `name (3)`… when a saved flow has it (case aside).
    fn free_name(&self, name: &str) -> String {
        let taken: Vec<String> = self.flows().into_iter().map(|(flow, _)| flow.name.to_lowercase()).collect();
        let is_free = |name: &str| !taken.contains(&name.to_lowercase());
        if is_free(name) {
            return name.to_owned();
        }
        let base = strip_counter(name);
        (2..).map(|n| format!("{base} ({n})")).find(|name| is_free(name)).expect("a free name")
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    /// The index as JSON, migrated to [`INDEX_VERSION`] when older; `None`
    /// when missing, damaged or not an index.
    fn read_index(&self) -> Option<Json> {
        let text = fs::read_to_string(self.index_path()).ok()?;
        let value: Json = serde_json::from_str(&text).ok()?;
        if value.get("format").and_then(Json::as_str) != Some(INDEX_FORMAT) || !value.is_object() {
            return None;
        }
        let version = value.get("version").and_then(Json::as_u64).unwrap_or(0);
        Some(migrate_index(value, version))
    }

    /// Changes the index with `change` (which says whether it changed
    /// anything) and writes it back, keeping fields this build doesn't know
    /// and a newer version number.
    fn update_index(&self, change: impl FnOnce(&mut Index) -> bool) -> io::Result<()> {
        let mut value = self.read_index().unwrap_or_else(|| serde_json::to_value(Index::default()).expect("an index serializes"));
        let mut index: Index = serde_json::from_value(value.clone()).unwrap_or_default();
        if !change(&mut index) {
            return Ok(());
        }
        let object = value.as_object_mut().expect("an index is an object");
        object.insert("format".into(), Json::from(INDEX_FORMAT));
        let version = object.get("version").and_then(Json::as_u64).unwrap_or(0).max(u64::from(INDEX_VERSION));
        object.insert("version".into(), Json::from(version));
        object.insert("default".into(), serde_json::to_value(&index.default).expect("ids serialize"));
        object.insert("projects".into(), serde_json::to_value(&index.projects).expect("ids serialize"));
        let text = serde_json::to_string_pretty(&value).expect("an index serializes");
        write_atomic(&self.index_path(), text.as_bytes())
    }
}

/// Older index formats up to [`INDEX_VERSION`], one step at a time
/// (`if version < 2 { value = v1_to_v2(value) }`…). Version 1 is the first;
/// an index without a version is read as version 1.
fn migrate_index(value: Json, version: u64) -> Json {
    let _ = version;
    value
}

fn read_flow(path: &Path) -> Result<Flow, LoadError> {
    let text = fs::read_to_string(path).map_err(|error| LoadError::Io(error.to_string()))?;
    crate::parse(&text)
}

fn not_a_file(id: &FlowId) -> String {
    if id.as_str() == BUILTIN_ID {
        "the built-in flow has no file".to_owned()
    } else if id.as_str() == OFF_ID {
        "no flow has no file".to_owned()
    } else {
        format!("`{id}` isn't a flow id")
    }
}

/// Whether `id` names a file in the flows folder: not the built-in or "No flow",
/// no path separators, `..`, drive colons or control characters (so a flow file a
/// user copied in under any plain name is still one of theirs).
fn file_id(id: &FlowId) -> bool {
    let id = id.as_str();
    !id.is_empty()
        && id != BUILTIN_ID
        && id != OFF_ID
        && id != "."
        && id != ".."
        && id.len() <= 128
        && !id.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
}

/// A new flow id: a uuid v7.
pub fn new_id() -> FlowId {
    FlowId::new(uuid::Uuid::now_v7().to_string())
}

/// `Name (2)` → `Name`.
fn strip_counter(name: &str) -> &str {
    let Some(open) = name.strip_suffix(')').and_then(|rest| rest.rfind(" (")) else { return name };
    let digits = &name[open + 2..name.len() - 1];
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) { &name[..open] } else { name }
}

fn summarize(flow: &Flow, path: PathBuf) -> FlowSummary {
    let agents = std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .flat_map(|graph| &graph.nodes)
        .filter(|node| node.kind.agent().is_some())
        .count();
    let errors = crate::validate(flow).iter().filter(|problem| problem.severity == Severity::Error).count();
    FlowSummary {
        id: flow.id.clone(),
        name: flow.name.clone(),
        summary: if flow.summary.trim().is_empty() { describe(flow) } else { flow.summary.clone() },
        agents,
        swarms: flow.swarms.len(),
        budget: flow.limits.budget,
        rev: flow.rev,
        path,
        errors,
        unavailable: None,
    }
}

/// A file that doesn't open, as the list shows it: its own `name` and `rev`
/// when its JSON reads (a newer dove's flow), else its file name.
fn unavailable(id: FlowId, path: PathBuf, error: LoadError) -> FlowSummary {
    let json: Option<Json> = fs::read_to_string(&path).ok().and_then(|text| serde_json::from_str(&text).ok());
    let field = |key: &str| json.as_ref().and_then(|json| json.get(key).cloned());
    let name = field("name").and_then(|name| name.as_str().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned));
    let rev = field("rev").and_then(|rev| rev.as_u64()).and_then(|rev| u32::try_from(rev).ok()).unwrap_or(0);
    FlowSummary {
        name: name.unwrap_or_else(|| id.to_string()),
        id,
        summary: String::new(),
        agents: 0,
        swarms: 0,
        budget: None,
        rev,
        path,
        errors: 0,
        unavailable: Some(error),
    }
}

/// A one-line outline of the top level's agents, in the order work reaches
/// them: `Orchestrator → C++ Agent ×3, IDA Agent ×2 → Summarizer ×12`.
/// Swarms show as their name; agents nothing reaches come last.
pub fn describe(flow: &Flow) -> String {
    let graph = &flow.graph;
    let label = |kind: &NodeKind| -> Option<String> {
        match kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                let role = if agent.role.trim().is_empty() { "Agent" } else { agent.role.trim() };
                Some(if agent.limits.copies > 1 { format!("{role} ×{}", agent.limits.copies) } else { role.to_owned() })
            }
            NodeKind::Swarm { swarm } => Some(flow.swarms.get(swarm).map_or_else(|| swarm.to_string(), |swarm| swarm.name.clone())),
            _ => None,
        }
    };
    // Breadth first from the triggers (without any: from the nodes no wire
    // leads to) over every wire but can-talk; agents print by the level they
    // are first reached at.
    let fed = |id: &NodeId| {
        graph.wires.iter().any(|wire| {
            &wire.to.node == id && wire.kind != crate::WireKind::CanTalk && wire.from.node != *id && graph.node(&wire.from.node).is_some()
        })
    };
    let mut level: BTreeMap<&str, usize> = BTreeMap::new();
    let mut frontier: Vec<&str> = graph.nodes.iter().filter(|node| node.kind.is_trigger()).map(|node| node.id.as_str()).collect();
    if frontier.is_empty() {
        frontier = graph.nodes.iter().filter(|node| !fed(&node.id)).map(|node| node.id.as_str()).collect();
    }
    for id in &frontier {
        level.insert(id, 0);
    }
    let mut depth = 0;
    while !frontier.is_empty() {
        depth += 1;
        let mut next = Vec::new();
        for wire in &graph.wires {
            if wire.kind == crate::WireKind::CanTalk || !frontier.contains(&wire.from.node.as_str()) {
                continue;
            }
            let to = wire.to.node.as_str();
            if !level.contains_key(to) {
                level.insert(to, depth);
                next.push(to);
            }
        }
        frontier = next;
    }
    let mut rows: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for node in &graph.nodes {
        let Some(text) = label(&node.kind) else { continue };
        let at = level.get(node.id.as_str()).copied().unwrap_or(usize::MAX);
        rows.entry(at).or_default().push(text);
    }
    rows.into_values().map(|names| names.join(", ")).collect::<Vec<_>>().join(" → ")
}

/// Writes `bytes` to `path` through a sibling temporary file renamed into
/// place (the directory is created when missing).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = write_temp(path, bytes)?;
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// The first half of [`write_atomic`]: the bytes in a temporary file beside
/// `path`, flushed to disk; `path` itself is untouched.
fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let temp =
        path.with_file_name(format!(".{}.{}-{}.tmp", name.to_string_lossy(), std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let mut file = fs::File::create(&temp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written.inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    Ok(temp)
}

/// A project's key in the index: the repository's main worktree root when
/// `cwd` is inside a git repository (so another worktree, or a subfolder,
/// maps the same), else the folder; `/` separators, lowercase on Windows.
/// Read from the `.git` files, without running git.
pub fn project_key(cwd: &Path) -> String {
    let cwd = normalize(&std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf()));
    let root = cwd.ancestors().find_map(repository_root).unwrap_or(cwd);
    key_text(&root)
}

/// When `dir` holds a `.git`: the root of its repository's main worktree.
fn repository_root(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dir.to_path_buf());
    }
    // A linked worktree (or a submodule): `gitdir: <repo>/.git/worktrees/<name>`,
    // whose `commondir` leads to the main `.git`.
    let text = fs::read_to_string(&dot_git).ok()?;
    let Some(git_dir) = text.lines().find_map(|line| line.trim().strip_prefix("gitdir:")).map(str::trim) else {
        return Some(dir.to_path_buf());
    };
    let git_dir = normalize(&dir.join(git_dir));
    let common = fs::read_to_string(git_dir.join("commondir")).ok().map(|common| normalize(&git_dir.join(common.trim())));
    match common {
        Some(common) if common.file_name().is_some_and(|name| name == ".git") => common.parent().map(Path::to_path_buf),
        // A submodule or a bare repository's worktree: the folder itself.
        _ => Some(dir.to_path_buf()),
    }
}

/// `path` without `.` and `..` (lexically; nothing is resolved on disk).
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn key_text(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/UNC/").map(|rest| format!("//{rest}")).unwrap_or(text);
    let text = text.strip_prefix("//?/").map(str::to_owned).unwrap_or(text);
    let mut text = dove_os::paths::fold_case_for(path, text);
    while text.len() > 1 && text.ends_with('/') && !text.ends_with(":/") {
        text.pop();
    }
    text
}

#[cfg(test)]
mod tests;
